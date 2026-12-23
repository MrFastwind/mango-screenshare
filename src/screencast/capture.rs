// Capture loop adapted from xdg-desktop-portal-luminous (GPL-3.0-or-later).
// It uses libwayshot for ext-image-copy-capture / wlr-screencopy and feeds
// frames into a PipeWire Video/Source stream.

use libwayshot::reexport::FailureReason;
use libwayshot::{WayshotConnection, WayshotTarget};
use pipewire::spa::pod::Pod;
use pipewire::spa::sys as libspa_sys;
use pipewire::{
    spa::{
        self,
        param::video::{VideoFormat, VideoInfoRaw},
        pod::{self, serialize::PodSerializer},
    },
    stream::StreamState,
};
use std::ffi::c_void;
use std::io;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::oneshot;
use wayland_client::protocol::wl_output;
use wayland_client::protocol::wl_shm::Format;
use wayland_client::WEnum;

#[derive(Debug, Clone)]
pub enum CaptureSpec {
    Monitor(String),
    Window { foreign_toplevel_id: String },
}

pub struct CaptureStream {
    node_id: u32,
    size: (u32, u32),
    stop_tx: Option<pipewire::channel::Sender<()>>,
    closed_rx: Option<oneshot::Receiver<()>>,
}

impl CaptureStream {
    pub fn node_id(&self) -> u32 {
        self.node_id
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn take_closed(&mut self) -> Option<oneshot::Receiver<()>> {
        self.closed_rx.take()
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        self.stop();
    }
}

struct StopGuard {
    stop_tx: Option<pipewire::channel::Sender<()>>,
    cancelled: Arc<AtomicBool>,
}

impl StopGuard {
    fn disarm(mut self) -> pipewire::channel::Sender<()> {
        self.stop_tx.take().expect("stop sender already disarmed")
    }
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub async fn start(spec: CaptureSpec, cursor_overlay: bool) -> anyhow::Result<CaptureStream> {
    let (ready_tx, ready_rx) = oneshot::channel::<anyhow::Result<()>>();
    let (node_tx, node_rx) = oneshot::channel::<anyhow::Result<(u32, (u32, u32))>>();
    let (closed_tx, closed_rx) = oneshot::channel::<()>();
    let (stop_tx, stop_rx) = pipewire::channel::channel::<()>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let guard = StopGuard {
        stop_tx: Some(stop_tx),
        cancelled: cancelled.clone(),
    };
    let thread_cancelled = cancelled.clone();

    std::thread::Builder::new()
        .name("mango-capture".into())
        .spawn(move || {
            match start_stream(spec, cursor_overlay, node_tx, closed_tx) {
                Ok((loop_, listener, _stream, context)) => {
                    let weak_loop = loop_.downgrade();
                    let receiver = stop_rx.attach(loop_.loop_(), move |()| {
                        if let Some(loop_) = weak_loop.upgrade() {
                            loop_.quit();
                        }
                    });
                    if ready_tx.send(Ok(())).is_err() || thread_cancelled.load(Ordering::SeqCst) {
                        drop(receiver);
                        drop(listener);
                        drop(context);
                        return;
                    }
                    loop_.run();
                    // Avoid the opposite drop order crashing libwayshot/pipewire.
                    drop(receiver);
                    drop(listener);
                    drop(context);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })?;

    ready_rx.await??;
    let (node_id, size) =
        match tokio::time::timeout(std::time::Duration::from_secs(15), node_rx).await {
            Ok(Ok(result)) => result?,
            Ok(Err(_)) => anyhow::bail!("capture thread stopped before publishing a PipeWire node"),
            Err(_) => anyhow::bail!("timeout waiting for PipeWire node"),
        };
    let stop_tx = guard.disarm();
    Ok(CaptureStream {
        node_id,
        size,
        stop_tx: Some(stop_tx),
        closed_rx: Some(closed_rx),
    })
}

fn resolve_target(
    conn: &WayshotConnection,
    spec: &CaptureSpec,
) -> anyhow::Result<(WayshotTarget, wl_output::Transform)> {
    match spec {
        CaptureSpec::Monitor(name) => conn
            .get_all_outputs()
            .iter()
            .find(|output| output.name == *name)
            .map(|output| {
                (
                    WayshotTarget::Screen(output.wl_output.clone()),
                    output.transform,
                )
            })
            .ok_or_else(|| anyhow::anyhow!("monitor {name} is not available")),
        CaptureSpec::Window {
            foreign_toplevel_id,
        } => {
            anyhow::ensure!(
                conn.toplevel_capture_support(),
                "compositor does not support window capture"
            );
            conn.get_all_toplevels()
                .iter()
                .find(|toplevel| toplevel.identifier == *foreign_toplevel_id)
                .map(|toplevel| {
                    (
                        WayshotTarget::Toplevel(toplevel.handle.clone()),
                        wl_output::Transform::Normal,
                    )
                })
                .ok_or_else(|| anyhow::anyhow!("window {foreign_toplevel_id} is not available"))
        }
    }
}

fn is_quarter_turn(transform: wl_output::Transform) -> bool {
    matches!(
        transform,
        wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270
    )
}

fn oriented_size(raw: libwayshot::Size, transform: wl_output::Transform) -> libwayshot::Size {
    if is_quarter_turn(transform) {
        libwayshot::Size {
            width: raw.height,
            height: raw.width,
        }
    } else {
        raw
    }
}

struct MappedMem {
    ptr: *mut u8,
    len: usize,
}

impl MappedMem {
    fn from_fd(fd: &OwnedFd, len: usize) -> io::Result<Self> {
        let ptr = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
                rustix::mm::MapFlags::SHARED,
                fd,
                0,
            )?
        };
        Ok(Self {
            ptr: ptr.cast(),
            len,
        })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for MappedMem {
    fn drop(&mut self) {
        unsafe {
            let _ = rustix::mm::munmap(self.ptr.cast(), self.len);
        }
    }
}

struct RotatedBuffers {
    raw: MappedMem,
    output: MappedMem,
    raw_width: usize,
    raw_height: usize,
    transform: wl_output::Transform,
}

struct CaptureBuffer {
    cast: libwayshot::screencast::WayshotScreenCast,
    rotation: Option<RotatedBuffers>,
}

impl CaptureBuffer {
    fn plain(cast: libwayshot::screencast::WayshotScreenCast) -> Self {
        Self {
            cast,
            rotation: None,
        }
    }

    fn rotated(cast: libwayshot::screencast::WayshotScreenCast, rotation: RotatedBuffers) -> Self {
        Self {
            cast,
            rotation: Some(rotation),
        }
    }

    fn screencast(&mut self) -> libwayshot::Result<()> {
        self.cast.screencast()?;
        if let Some(rotation) = &mut self.rotation {
            transform_frame(
                rotation.raw.as_mut_slice(),
                rotation.output.as_mut_slice(),
                rotation.raw_width,
                rotation.raw_height,
                rotation.transform,
            );
        }
        Ok(())
    }

    fn current_size(&self) -> libwayshot::Size<i32> {
        self.cast.current_size()
    }
}

fn transform_frame(
    src: &[u8],
    dst: &mut [u8],
    src_w: usize,
    src_h: usize,
    transform: wl_output::Transform,
) {
    let (dst_w, dst_h) = if is_quarter_turn(transform) {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };
    debug_assert_eq!(src.len(), src_w * src_h * 4);
    debug_assert_eq!(dst.len(), dst_w * dst_h * 4);

    for y in 0..dst_h {
        for x in 0..dst_w {
            let (sx, sy) = match transform {
                wl_output::Transform::Normal => (x, y),
                wl_output::Transform::_90 => (y, src_h - 1 - x),
                wl_output::Transform::_180 => (src_w - 1 - x, src_h - 1 - y),
                wl_output::Transform::_270 => (src_w - 1 - y, x),
                wl_output::Transform::Flipped => (src_w - 1 - x, y),
                wl_output::Transform::Flipped90 => (y, x),
                wl_output::Transform::Flipped180 => (x, src_h - 1 - y),
                wl_output::Transform::Flipped270 => (src_w - 1 - y, src_h - 1 - x),
                _ => (x, y),
            };
            let src_offset = (sy * src_w + sx) * 4;
            let dst_offset = (y * dst_w + x) * 4;
            dst[dst_offset..dst_offset + 4].copy_from_slice(&src[src_offset..src_offset + 4]);
        }
    }
}

struct StreamingData {
    chosen_format: Option<Format>,
    connection: WayshotConnection,
    overlay_cursor: bool,
    available_video_formats: Vec<VideoFormat>,
    size: libwayshot::Size,
    raw_size: libwayshot::Size,
    transform: wl_output::Transform,
    target: WayshotTarget,
    gbm_support: bool,
    closed_tx: Option<oneshot::Sender<()>>,
}

impl StreamingData {
    fn notify_closed(&mut self) {
        if let Some(tx) = self.closed_tx.take() {
            let _ = tx.send(());
        }
    }

    fn process(&mut self, stream: &pipewire::stream::Stream) {
        let buffer = unsafe { stream.dequeue_raw_buffer() };
        if buffer.is_null() {
            return;
        }
        let user_data = unsafe { (*buffer).user_data as *mut CaptureBuffer };
        if user_data.is_null() {
            unsafe { stream.queue_raw_buffer(buffer) };
            return;
        }
        let cast = unsafe { &mut *user_data };
        match cast.screencast() {
            Err(libwayshot::Error::FramecopyFailedWithReason(WEnum::Value(
                FailureReason::BufferConstraints,
            ))) => {
                let size = cast.current_size();
                self.raw_size = libwayshot::Size {
                    width: size.width.max(0) as u32,
                    height: size.height.max(0) as u32,
                };
                self.size = oriented_size(self.raw_size, self.transform);
                let libwayshot::Size { width, height } = self.size;
                let format = format(width, height, self.available_video_formats.clone());
                let buffers = buffers(width, height);
                let params = &mut [
                    pod::Pod::from_bytes(&format).unwrap(),
                    pod::Pod::from_bytes(&buffers).unwrap(),
                ];
                if let Err(err) = stream.update_params(params) {
                    tracing::error!("failed to update pipewire params: {err}");
                }
            }
            Err(libwayshot::Error::FramecopyFailedWithReason(WEnum::Value(
                FailureReason::Stopped,
            ))) => {
                tracing::info!("screencast target stopped");
                let _ = stream.set_active(false);
                self.notify_closed();
            }
            Err(e) => {
                tracing::error!("screencast capture failed: {e}");
                if !self.target.is_alive() {
                    let _ = stream.set_active(false);
                    self.notify_closed();
                }
            }
            Ok(()) => {}
        }
        unsafe { stream.queue_raw_buffer(buffer) };
    }

    fn add_buffer(&mut self, buffer: *mut pipewire::sys::pw_buffer) {
        let libwayshot::Size { width, height } = self.size;
        let libwayshot::Size {
            width: raw_width,
            height: raw_height,
        } = self.raw_size;
        let buf = unsafe { &mut *(*buffer).buffer };
        let datas = unsafe { slice::from_raw_parts_mut(buf.datas, buf.n_datas as usize) };
        let mut unit = None;

        if (datas[0].type_ & (1 << spa::sys::SPA_DATA_DmaBuf) != 0) && self.gbm_support {
            match self
                .connection
                .create_screencast_with_dmabuf(self.target.clone(), self.overlay_cursor)
            {
                Ok(cast) => {
                    let bo = cast.dmabuf_bo().expect("dmabuf screencast has GBM buffer");
                    let plane_len = bo.plane_count() as usize;
                    let loop_len = plane_len.min(datas.len());
                    let bo_height = bo.height();
                    #[allow(clippy::needless_range_loop)]
                    for index in 0..loop_len {
                        let data = &mut datas[index];
                        let plane_fd = bo.fd_for_plane(index as i32).unwrap();
                        let plane_offset = bo.offset(index as i32);
                        let plane_stride = bo.stride_for_plane(index as i32);
                        let plane_size = plane_stride * bo_height;
                        data.type_ = spa::sys::SPA_DATA_DmaBuf;
                        data.flags = 0;
                        data.fd = plane_fd.into_raw_fd() as _;
                        data.data = std::ptr::null_mut();
                        data.maxsize = plane_offset + plane_size;
                        data.mapoffset = 0;
                        let chunk = unsafe { &mut *data.chunk };
                        chunk.size = plane_size;
                        chunk.offset = plane_offset;
                        chunk.stride = plane_stride as i32;
                    }
                    unit = Some(CaptureBuffer::plain(cast));
                }
                Err(e) => tracing::error!("failed to allocate dmabuf capture buffer: {e}"),
            }
        } else if datas.len() == 1 {
            let data = &mut datas[0];
            let chosen = self.chosen_format.unwrap_or(Format::Argb8888);
            if is_quarter_turn(self.transform) {
                let raw_bytes = raw_width as usize * raw_height as usize * 4;
                let out_bytes = width as usize * height as usize * 4;
                let setup = (|| -> anyhow::Result<(OwnedFd, CaptureBuffer)> {
                    let raw_fd = rustix::fs::memfd_create(
                        c"mango-screenshare-raw",
                        rustix::fs::MemfdFlags::CLOEXEC,
                    )?;
                    let out_fd = rustix::fs::memfd_create(
                        c"mango-screenshare",
                        rustix::fs::MemfdFlags::CLOEXEC,
                    )?;
                    rustix::fs::ftruncate(&raw_fd, raw_bytes as _)?;
                    rustix::fs::ftruncate(&out_fd, out_bytes as _)?;
                    let cast = self.connection.create_screencast_with_shm(
                        self.target.clone(),
                        self.overlay_cursor,
                        chosen,
                        &raw_fd,
                    )?;
                    let raw_map = MappedMem::from_fd(&raw_fd, raw_bytes)?;
                    let out_map = MappedMem::from_fd(&out_fd, out_bytes)?;
                    Ok((
                        out_fd,
                        CaptureBuffer::rotated(
                            cast,
                            RotatedBuffers {
                                raw: raw_map,
                                output: out_map,
                                raw_width: raw_width as usize,
                                raw_height: raw_height as usize,
                                transform: self.transform,
                            },
                        ),
                    ))
                })();
                match setup {
                    Ok((out_fd, capture)) => {
                        data.type_ = libspa_sys::SPA_DATA_MemFd;
                        data.flags = 0;
                        data.fd = out_fd.into_raw_fd() as _;
                        data.data = std::ptr::null_mut();
                        data.maxsize = out_bytes as u32;
                        data.mapoffset = 0;
                        let chunk = unsafe { &mut *data.chunk };
                        chunk.size = out_bytes as u32;
                        chunk.offset = 0;
                        chunk.stride = 4 * width as i32;
                        unit = Some(capture);
                    }
                    Err(e) => tracing::error!("failed to allocate rotated shm capture buffer: {e}"),
                }
            } else {
                let fd =
                    rustix::fs::memfd_create(c"mango-screenshare", rustix::fs::MemfdFlags::CLOEXEC)
                        .unwrap();
                rustix::fs::ftruncate(&fd, (width * height * 4) as _).unwrap();
                match self.connection.create_screencast_with_shm(
                    self.target.clone(),
                    self.overlay_cursor,
                    chosen,
                    &fd,
                ) {
                    Ok(cast) => {
                        data.type_ = libspa_sys::SPA_DATA_MemFd;
                        data.flags = 0;
                        data.fd = fd.into_raw_fd() as _;
                        data.data = std::ptr::null_mut();
                        data.maxsize = width * height * 4;
                        data.mapoffset = 0;
                        let chunk = unsafe { &mut *data.chunk };
                        chunk.size = width * height * 4;
                        chunk.offset = 0;
                        chunk.stride = 4 * width as i32;
                        unit = Some(CaptureBuffer::plain(cast));
                    }
                    Err(e) => tracing::error!("failed to allocate shm capture buffer: {e}"),
                }
            }
        }

        unsafe {
            (*buffer).user_data = match unit {
                Some(capture) => Box::into_raw(Box::new(capture)) as *mut c_void,
                None => std::ptr::null_mut(),
            };
        }
    }

    fn remove_buffer(&self, buffer: *mut pipewire::sys::pw_buffer) {
        let buf = unsafe { &mut *(*buffer).buffer };
        let datas = unsafe { slice::from_raw_parts_mut(buf.datas, buf.n_datas as usize) };
        for data in datas {
            if data.fd >= 0 {
                unsafe { drop(OwnedFd::from_raw_fd(data.fd as _)) };
                data.fd = -1;
            }
        }
        let user_data = unsafe { (*buffer).user_data as *mut CaptureBuffer };
        if !user_data.is_null() {
            unsafe { drop(Box::from_raw(user_data)) };
            unsafe { (*buffer).user_data = std::ptr::null_mut() };
        }
    }

    fn param_changed(&mut self, id: u32, pod: Option<&Pod>) {
        if id != libspa_sys::SPA_PARAM_Format {
            return;
        }
        if let Some(pod) = pod {
            let mut chosen_format_info = VideoInfoRaw::new();
            match chosen_format_info.parse(pod) {
                Ok(_) => match spa_format_to_wl_shm(chosen_format_info.format()) {
                    Some(format) => self.chosen_format = Some(format),
                    None => tracing::error!(
                        "could not convert SPA format {:?} to wl_shm format",
                        chosen_format_info.format()
                    ),
                },
                Err(e) => tracing::error!("could not parse format chosen by PipeWire: {e}"),
            }
        }
    }
}

type PipewireStreamResult = (
    pipewire::main_loop::MainLoopRc,
    pipewire::stream::StreamListener<StreamingData>,
    pipewire::stream::StreamRc,
    pipewire::context::ContextRc,
);

fn start_stream(
    spec: CaptureSpec,
    overlay_cursor: bool,
    node_tx: oneshot::Sender<anyhow::Result<(u32, (u32, u32))>>,
    closed_tx: oneshot::Sender<()>,
) -> anyhow::Result<PipewireStreamResult> {
    let mut connection = WayshotConnection::new()?;
    let (target, transform) = resolve_target(&connection, &spec)?;

    let loop_ = pipewire::main_loop::MainLoopRc::new(None)?;
    let context = pipewire::context::ContextRc::new(&loop_, None)?;
    let core = context.connect_rc(None)?;

    let stream_name = format!("mango-screenshare-{}", std::process::id());
    let stream = pipewire::stream::StreamRc::new(
        core,
        stream_name.as_str(),
        pipewire::properties::properties! {
            "media.class" => "Video/Source",
            "node.name" => "mango-screenshare",
        },
    )?;

    let mut gbm_support = std::env::var("MANGO_SCREENSHARE_DMABUF").is_ok_and(|v| v == "1")
        && transform == wl_output::Transform::Normal
        && connection.try_init_dmabuf(target.clone()).is_ok();
    let mut dmabuf_format = None;
    if gbm_support {
        match connection.create_screencast_with_dmabuf(target.clone(), overlay_cursor) {
            Ok(trial) => {
                dmabuf_format = trial
                    .dmabuf_bo()
                    .and_then(|bo| drm_format_to_spa(bo.format()));
                if dmabuf_format.is_none() {
                    tracing::warn!(
                        "compositor offered an unsupported dmabuf format; falling back to shm"
                    );
                    gbm_support = false;
                }
            }
            Err(e) => {
                tracing::warn!("dmabuf capture unavailable ({e}); falling back to shm");
                gbm_support = false;
            }
        }
    }

    let frame_format_list = connection.get_available_frame_formats(&target)?;
    if frame_format_list.is_empty() {
        anyhow::bail!("compositor did not advertise any capture formats");
    }
    let raw_size = frame_format_list[0].size;
    let oriented = oriented_size(raw_size, transform);
    let libwayshot::Size { width, height } = oriented;
    let available_video_formats: Vec<VideoFormat> = if gbm_support {
        // libwayshot's dmabuf path picks the compositor's first dmabuf format
        // (regardless of PipeWire negotiation), so only advertise that exact
        // format. Otherwise consumers may interpret the planes as another
        // channel order and colors become wrong.
        dmabuf_format.into_iter().collect()
    } else {
        frame_format_list
            .iter()
            .filter_map(|frame_format| wl_shm_format_to_spa(frame_format.format))
            .collect()
    };
    if available_video_formats.is_empty() {
        anyhow::bail!("no supported capture formats available");
    }

    let mut node_tx = Some(node_tx);
    let listener = stream
        .add_local_listener_with_user_data(StreamingData {
            chosen_format: None,
            connection,
            overlay_cursor,
            available_video_formats: available_video_formats.clone(),
            size: oriented,
            raw_size,
            transform,
            target,
            gbm_support,
            closed_tx: Some(closed_tx),
        })
        .state_changed(move |stream, data, _old, new| {
            tracing::debug!("pipewire stream state changed to {new:?}");
            match new {
                StreamState::Paused => {
                    if let Some(tx) = node_tx.take() {
                        let _ = tx.send(Ok((stream.node_id(), (width, height))));
                    }
                }
                StreamState::Error(e) => {
                    tracing::error!("pipewire stream error: {e}");
                    if let Some(tx) = node_tx.take() {
                        let _ = tx.send(Err(anyhow::anyhow!("pipewire stream error: {e}")));
                    }
                    data.notify_closed();
                }
                _ => {}
            }
        })
        .param_changed(|_stream, streaming_data, id, pod| {
            streaming_data.param_changed(id, pod);
        })
        .add_buffer(|_, data, buffer| {
            data.add_buffer(buffer);
        })
        .remove_buffer(|_, data, buffer| {
            data.remove_buffer(buffer);
        })
        .process(|stream, streaming_data| {
            streaming_data.process(stream);
        })
        .register()?;

    let format = format(width, height, available_video_formats);
    let buffers = buffers(width, height);
    let params = &mut [
        pod::Pod::from_bytes(&format).unwrap(),
        pod::Pod::from_bytes(&buffers).unwrap(),
    ];
    let flags = pipewire::stream::StreamFlags::ALLOC_BUFFERS;
    stream.connect(pipewire::spa::utils::Direction::Output, None, flags, params)?;

    Ok((loop_, listener, stream, context))
}

fn value_to_bytes(value: pod::Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut cursor = io::Cursor::new(&mut bytes);
    PodSerializer::serialize(&mut cursor, &value).unwrap();
    bytes
}

fn buffers(width: u32, height: u32) -> Vec<u8> {
    value_to_bytes(pod::Value::Object(pod::Object {
        type_: libspa_sys::SPA_TYPE_OBJECT_ParamBuffers,
        id: libspa_sys::SPA_PARAM_Buffers,
        properties: vec![
            pod::Property {
                key: libspa_sys::SPA_PARAM_BUFFERS_size,
                flags: pod::PropertyFlags::empty(),
                value: pod::Value::Int(width as i32 * height as i32 * 4),
            },
            pod::Property {
                key: libspa_sys::SPA_PARAM_BUFFERS_stride,
                flags: pod::PropertyFlags::empty(),
                value: pod::Value::Int(width as i32 * 4),
            },
            pod::Property {
                key: libspa_sys::SPA_PARAM_BUFFERS_align,
                flags: pod::PropertyFlags::empty(),
                value: pod::Value::Int(16),
            },
            pod::Property {
                key: libspa_sys::SPA_PARAM_BUFFERS_blocks,
                flags: pod::PropertyFlags::empty(),
                value: pod::Value::Int(1),
            },
            pod::Property {
                key: libspa_sys::SPA_PARAM_BUFFERS_buffers,
                flags: pod::PropertyFlags::empty(),
                value: pod::Value::Choice(pod::ChoiceValue::Int(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Range {
                        default: 4,
                        min: 1,
                        max: 32,
                    },
                ))),
            },
        ],
    }))
}

fn format(width: u32, height: u32, available_video_formats: Vec<VideoFormat>) -> Vec<u8> {
    let mut obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle { width, height },
            spa::utils::Rectangle { width, height },
            spa::utils::Rectangle { width, height }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    );

    let format_choice =
        pod::Value::Choice(pod::ChoiceValue::Id(spa::utils::Choice::<spa::utils::Id>(
            spa::utils::ChoiceFlags::empty(),
            spa::utils::ChoiceEnum::<spa::utils::Id>::Enum {
                default: spa::utils::Id(available_video_formats[0].as_raw()),
                alternatives: available_video_formats
                    .iter()
                    .map(|f| spa::utils::Id(f.as_raw()))
                    .collect(),
            },
        )));
    obj.properties.push(pod::Property {
        key: spa::param::format::FormatProperties::VideoFormat.as_raw(),
        flags: pod::PropertyFlags::empty(),
        value: format_choice,
    });
    value_to_bytes(pod::Value::Object(obj))
}

fn spa_format_to_wl_shm(format: VideoFormat) -> Option<Format> {
    match format {
        VideoFormat::BGRA => Some(Format::Argb8888),
        VideoFormat::BGRx => Some(Format::Xrgb8888),
        VideoFormat::ABGR => Some(Format::Rgba8888),
        VideoFormat::xBGR => Some(Format::Rgbx8888),
        VideoFormat::RGBA => Some(Format::Abgr8888),
        VideoFormat::RGBx => Some(Format::Xbgr8888),
        VideoFormat::ARGB => Some(Format::Bgra8888),
        VideoFormat::xRGB => Some(Format::Bgrx8888),
        VideoFormat::xRGB_210LE => Some(Format::Xrgb2101010),
        VideoFormat::xBGR_210LE => Some(Format::Xbgr2101010),
        VideoFormat::RGBx_102LE => Some(Format::Rgbx1010102),
        VideoFormat::BGRx_102LE => Some(Format::Bgrx1010102),
        VideoFormat::ARGB_210LE => Some(Format::Argb2101010),
        VideoFormat::ABGR_210LE => Some(Format::Abgr2101010),
        VideoFormat::RGBA_102LE => Some(Format::Rgba1010102),
        VideoFormat::BGRA_102LE => Some(Format::Bgra1010102),
        _ => None,
    }
}

fn drm_format_to_spa(format: gbm::Format) -> Option<VideoFormat> {
    use gbm::Format as F;
    match format {
        F::Xrgb8888 => Some(VideoFormat::BGRx),
        F::Argb8888 => Some(VideoFormat::BGRA),
        F::Xbgr8888 => Some(VideoFormat::RGBx),
        F::Abgr8888 => Some(VideoFormat::RGBA),
        F::Xrgb2101010 => Some(VideoFormat::xRGB_210LE),
        F::Xbgr2101010 => Some(VideoFormat::xBGR_210LE),
        F::Argb2101010 => Some(VideoFormat::ARGB_210LE),
        F::Abgr2101010 => Some(VideoFormat::ABGR_210LE),
        _ => None,
    }
}

fn wl_shm_format_to_spa(format: Format) -> Option<VideoFormat> {
    match format {
        Format::Argb8888 => Some(VideoFormat::BGRA),
        Format::Xrgb8888 => Some(VideoFormat::BGRx),
        Format::Rgba8888 => Some(VideoFormat::ABGR),
        Format::Rgbx8888 => Some(VideoFormat::xBGR),
        Format::Abgr8888 => Some(VideoFormat::RGBA),
        Format::Xbgr8888 => Some(VideoFormat::RGBx),
        Format::Bgra8888 => Some(VideoFormat::ARGB),
        Format::Bgrx8888 => Some(VideoFormat::xRGB),
        Format::Xrgb2101010 => Some(VideoFormat::xRGB_210LE),
        Format::Xbgr2101010 => Some(VideoFormat::xBGR_210LE),
        Format::Rgbx1010102 => Some(VideoFormat::RGBx_102LE),
        Format::Bgrx1010102 => Some(VideoFormat::BGRx_102LE),
        Format::Argb2101010 => Some(VideoFormat::ARGB_210LE),
        Format::Abgr2101010 => Some(VideoFormat::ABGR_210LE),
        Format::Rgba1010102 => Some(VideoFormat::RGBA_102LE),
        Format::Bgra1010102 => Some(VideoFormat::BGRA_102LE),
        _ => None,
    }
}

#[cfg(test)]
mod transform_tests {
    use super::*;

    fn sample_frame() -> Vec<u8> {
        (0u8..6)
            .flat_map(|pixel| [pixel, pixel, pixel, 255])
            .collect()
    }

    fn first_channel(frame: &[u8]) -> Vec<u8> {
        frame.chunks(4).map(|pixel| pixel[0]).collect()
    }

    #[test]
    fn quarter_turn_transforms_rotate_clockwise() {
        let src = sample_frame();
        let mut dst = vec![0; src.len()];
        transform_frame(&src, &mut dst, 2, 3, wl_output::Transform::_90);
        assert_eq!(first_channel(&dst), vec![4, 2, 0, 5, 3, 1]);
    }

    #[test]
    fn normal_transform_is_identity() {
        let src = sample_frame();
        let mut dst = vec![0; src.len()];
        transform_frame(&src, &mut dst, 2, 3, wl_output::Transform::Normal);
        assert_eq!(dst, src);
    }

    #[test]
    fn flipped_transform_mirrors_horizontally() {
        let src = sample_frame();
        let mut dst = vec![0; src.len()];
        transform_frame(&src, &mut dst, 2, 3, wl_output::Transform::Flipped);
        assert_eq!(first_channel(&dst), vec![1, 0, 3, 2, 5, 4]);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    type FrameData = (Vec<u8>, u32, u32, VideoFormat);

    fn consume_first_frame(target: u32) -> anyhow::Result<FrameData> {
        use pipewire as pw;
        let (tx, rx) = std::sync::mpsc::channel();
        let consumer = std::thread::spawn(move || -> anyhow::Result<()> {
            pw::init();
            let mainloop = pw::main_loop::MainLoopRc::new(None)?;
            let context = pw::context::ContextRc::new(&mainloop, None)?;
            let core = context.connect_rc(None)?;
            let stream = pw::stream::StreamRc::new(
                core,
                "mango-test-consumer",
                pw::properties::properties! {
                    *pw::keys::MEDIA_TYPE => "Video",
                    *pw::keys::MEDIA_CATEGORY => "Capture",
                    *pw::keys::MEDIA_ROLE => "Camera",
                },
            )?;
            let state = ConsumerState {
                format: Default::default(),
                sender: Some(tx),
            };
            let process_loop = mainloop.clone();
            let listener = stream
                .add_local_listener_with_user_data(state)
                .param_changed(|_, user_data, id, pod| {
                    if id != spa::param::ParamType::Format.as_raw() {
                        return;
                    }
                    if let Some(pod) = pod {
                        let _ = user_data.format.parse(pod);
                    }
                })
                .process(move |stream, user_data| {
                    let Some(mut buffer) = stream.dequeue_buffer() else {
                        return;
                    };
                    let datas = buffer.datas_mut();
                    let Some(data) = datas.first_mut() else {
                        return;
                    };
                    let len = data.chunk().size() as usize;
                    let fd = data.fd();
                    let all = std::fs::read(format!("/proc/self/fd/{fd}")).unwrap_or_default();
                    let size = user_data.format.size();
                    let len = len.min(all.len());
                    if let Some(tx) = user_data.sender.take() {
                        let _ = tx.send((
                            all[..len].to_vec(),
                            size.width,
                            size.height,
                            user_data.format.format(),
                        ));
                        process_loop.quit();
                    }
                })
                .register()?;
            let obj = spa::pod::object!(
                spa::utils::SpaTypes::ObjectParamFormat,
                spa::param::ParamType::EnumFormat,
                spa::pod::property!(
                    spa::param::format::FormatProperties::MediaType,
                    Id,
                    spa::param::format::MediaType::Video
                ),
                spa::pod::property!(
                    spa::param::format::FormatProperties::MediaSubtype,
                    Id,
                    spa::param::format::MediaSubtype::Raw
                ),
                spa::pod::property!(
                    spa::param::format::FormatProperties::VideoFormat,
                    Choice,
                    Enum,
                    Id,
                    spa::param::video::VideoFormat::BGRA,
                    spa::param::video::VideoFormat::BGRA,
                    spa::param::video::VideoFormat::BGRx,
                    spa::param::video::VideoFormat::RGBA,
                    spa::param::video::VideoFormat::RGBx,
                    spa::param::video::VideoFormat::BGRx_102LE,
                    spa::param::video::VideoFormat::BGRA_102LE
                ),
                spa::pod::property!(
                    spa::param::format::FormatProperties::VideoSize,
                    Choice,
                    Range,
                    Rectangle,
                    spa::utils::Rectangle {
                        width: 1920,
                        height: 1080
                    },
                    spa::utils::Rectangle {
                        width: 1,
                        height: 1
                    },
                    spa::utils::Rectangle {
                        width: 8192,
                        height: 8192
                    }
                ),
                spa::pod::property!(
                    spa::param::format::FormatProperties::VideoFramerate,
                    Choice,
                    Range,
                    Fraction,
                    spa::utils::Fraction { num: 60, denom: 1 },
                    spa::utils::Fraction { num: 0, denom: 1 },
                    spa::utils::Fraction {
                        num: 1000,
                        denom: 1
                    }
                ),
            );
            let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
                std::io::Cursor::new(Vec::new()),
                &spa::pod::Value::Object(obj),
            )?
            .0
            .into_inner();
            let mut params = [Pod::from_bytes(&values).unwrap()];
            stream.connect(
                spa::utils::Direction::Input,
                Some(target),
                pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
                &mut params,
            )?;
            mainloop.run();
            drop(listener);
            Ok(())
        });
        let frame = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|e| anyhow::anyhow!("timeout waiting for frame: {e}"))?;
        consumer
            .join()
            .map_err(|_| anyhow::anyhow!("consumer thread panicked"))??;
        Ok(frame)
    }

    struct ConsumerState {
        format: spa::param::video::VideoInfoRaw,
        sender: Option<std::sync::mpsc::Sender<FrameData>>,
    }

    #[tokio::test]
    #[ignore = "requires a live Mango Wayland session"]
    async fn live_monitor_capture_delivers_a_frame() {
        let outputs = crate::mango_ipc::list_outputs().expect("mmsg outputs");
        let name = outputs.first().expect("monitor").name.clone();
        let mut stream = start(CaptureSpec::Monitor(name), false)
            .await
            .expect("monitor capture should start");
        let _ = consume_first_frame(stream.node_id()).expect("consumer should receive a frame");
        stream.stop();
    }

    #[tokio::test]
    #[ignore = "requires a live Mango Wayland session with a rotated monitor"]
    async fn live_transformed_monitor_capture_orientation() {
        let conn = WayshotConnection::new().expect("wayland connection");
        let outputs = conn.get_all_outputs();
        let Some(output) = outputs
            .iter()
            .find(|output| output.transform != wl_output::Transform::Normal)
        else {
            return;
        };
        let name = output.name.clone();
        let logical = output.logical_size();
        let expected = (logical.width, logical.height);
        let mut stream = start(CaptureSpec::Monitor(name), false)
            .await
            .expect("rotated monitor capture should start");
        assert_eq!(stream.size(), expected);
        let (bytes, width, height, format) =
            consume_first_frame(stream.node_id()).expect("consumer should receive a frame");
        eprintln!(
            "rotated frame: {width}x{height} format={format:?} bytes={}",
            bytes.len()
        );
        std::fs::write("/tmp/opencode/rotated.raw", &bytes).unwrap();
        std::fs::write(
            "/tmp/opencode/rotated.txt",
            format!("{width} {height} {format:?}\n"),
        )
        .unwrap();
        assert_eq!((width, height), expected);
        stream.stop();
    }

    #[tokio::test]
    #[ignore = "requires a live Mango Wayland session with a window"]
    async fn live_window_capture_delivers_a_frame() {
        let windows = crate::mango_ipc::list_windows().expect("mmsg clients");
        let Some(window) = windows.first() else {
            return;
        };
        let mut stream = start(
            CaptureSpec::Window {
                foreign_toplevel_id: window.foreign_toplevel_id.clone(),
            },
            false,
        )
        .await
        .expect("window capture should start");
        let _ = consume_first_frame(stream.node_id()).expect("consumer should receive a frame");
        stream.stop();
    }

    #[tokio::test]
    #[ignore = "requires a live Mango Wayland session"]
    async fn live_monitor_capture_publishes_a_pipewire_node() {
        let outputs = crate::mango_ipc::list_outputs().expect("mmsg outputs");
        let name = outputs
            .first()
            .expect("at least one active monitor")
            .name
            .clone();
        let mut stream = start(CaptureSpec::Monitor(name), false)
            .await
            .expect("monitor capture should start");
        assert!(stream.node_id() > 0);
        assert!(stream.size().0 > 0 && stream.size().1 > 0);
        stream.stop();
    }

    #[tokio::test]
    #[ignore = "requires a live Mango Wayland session with a window"]
    async fn live_window_capture_publishes_a_pipewire_node() {
        let windows = crate::mango_ipc::list_windows().expect("mmsg clients");
        let Some(window) = windows.first() else {
            return;
        };
        let mut stream = start(
            CaptureSpec::Window {
                foreign_toplevel_id: window.foreign_toplevel_id.clone(),
            },
            true,
        )
        .await
        .expect("window capture should start");
        assert!(stream.node_id() > 0);
        assert!(stream.size().0 > 0 && stream.size().1 > 0);
        stream.stop();
    }
}
