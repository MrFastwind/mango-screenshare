use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::time::timeout;
use zbus::zvariant::ObjectPath;

const BACKEND: &str = "org.freedesktop.impl.portal.desktop.mango";
const BASE: &str = "/org/freedesktop/portal/desktop";
const SESSION: &str = "/org/freedesktop/portal/desktop/session/test/capture";
const DEADLINE: Duration = Duration::from_secs(5);

type Response = (u32, HashMap<String, OwnedValue>);

struct TestBus(Child);

impl TestBus {
    fn start() -> (Self, String) {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("D-Bus tests require dbus-daemon");
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        (Self(child), address.trim().to_owned())
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    server: Connection,
    client: Connection,
    sessions: Arc<Mutex<HashMap<String, CaptureSession>>>,
    _bus: TestBus,
}

impl Fixture {
    async fn new() -> Self {
        let (bus, address) = TestBus::start();
        let server = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .name(BACKEND)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let portal = ScreenCastInterface::new(server.clone());
        let sessions = portal.state.clone();
        server
            .object_server()
            .at(BASE, dispatch::OrderedScreenCast::new(portal))
            .await
            .unwrap();
        Self {
            server,
            client,
            sessions,
            _bus: bus,
        }
    }

    async fn create(&self) {
        let response: Response = self
            .client
            .call_method(
                Some(BACKEND),
                BASE,
                Some("org.freedesktop.impl.portal.ScreenCast"),
                "CreateSession",
                &(
                    ObjectPath::try_from("/org/freedesktop/portal/desktop/request/test/create")
                        .unwrap(),
                    ObjectPath::try_from(SESSION).unwrap(),
                    "test.app",
                    HashMap::<String, OwnedValue>::new(),
                ),
            )
            .await
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert_eq!(response.0, 0);
        assert!(self.sessions.lock().await.contains_key(SESSION));
    }

    async fn start_without_source(&self) -> zbus::Result<Response> {
        self.client
            .call_method(
                Some(BACKEND),
                BASE,
                Some("org.freedesktop.impl.portal.ScreenCast"),
                "Start",
                &(
                    ObjectPath::try_from("/org/freedesktop/portal/desktop/request/test/start")
                        .unwrap(),
                    ObjectPath::try_from(SESSION).unwrap(),
                    "test.app",
                    "",
                    HashMap::<String, OwnedValue>::new(),
                ),
            )
            .await
            .map(|reply| reply.body().deserialize().unwrap())
    }

    async fn close(&self, path: &str, interface: &str) {
        timeout(
            DEADLINE,
            self.client
                .call_method(Some(BACKEND), path, Some(interface), "Close", &()),
        )
        .await
        .unwrap()
        .unwrap();
    }

    async fn assert_unexported(&self, path: &str, interface: &str) {
        let reply = self
            .client
            .call_method(
                Some(BACKEND),
                path,
                Some("org.freedesktop.DBus.Introspectable"),
                "Introspect",
                &(),
            )
            .await;
        match reply {
            Ok(reply) => {
                let xml: String = reply.body().deserialize().unwrap();
                assert!(!xml.contains(interface), "object still exported: {xml}");
            }
            Err(zbus::Error::MethodError(name, _, _)) => {
                assert_eq!(name.as_str(), "org.freedesktop.DBus.Error.UnknownObject")
            }
            Err(error) => panic!("unexpected introspection failure: {error}"),
        }
    }
}

#[tokio::test]
async fn request_close_is_sticky_and_does_not_cancel_another_request() {
    let fixture = Fixture::new().await;
    let first_path = "/org/freedesktop/portal/desktop/request/test/first";
    let second_path = "/org/freedesktop/portal/desktop/request/test/second";
    let first = Request::export(&fixture.server, ObjectPath::try_from(first_path).unwrap())
        .await
        .unwrap();
    let second = Request::export(&fixture.server, ObjectPath::try_from(second_path).unwrap())
        .await
        .unwrap();
    fixture
        .close(first_path, "org.freedesktop.impl.portal.Request")
        .await;
    timeout(DEADLINE, first.cancelled()).await.unwrap();
    assert!(first.finish().await);
    assert!(!second.finish().await);
    fixture
        .assert_unexported(first_path, "org.freedesktop.impl.portal.Request")
        .await;
    fixture
        .assert_unexported(second_path, "org.freedesktop.impl.portal.Request")
        .await;
}

#[tokio::test]
async fn session_close_removes_session_object() {
    let fixture = Fixture::new().await;
    fixture.create().await;
    let session = zbus::Proxy::new(
        &fixture.client,
        BACKEND,
        SESSION,
        "org.freedesktop.impl.portal.Session",
    )
    .await
    .unwrap();
    assert_eq!(session.get_property::<u32>("version").await.unwrap(), 1);
    fixture
        .close(SESSION, "org.freedesktop.impl.portal.Session")
        .await;
    assert!(!fixture.sessions.lock().await.contains_key(SESSION));
    fixture
        .assert_unexported(SESSION, "org.freedesktop.impl.portal.Session")
        .await;
}

#[tokio::test]
async fn start_without_selected_source_is_rejected_without_leaking_session() {
    let fixture = Fixture::new().await;
    fixture.create().await;
    let result = timeout(DEADLINE, fixture.start_without_source())
        .await
        .unwrap();
    assert!(result.is_err());
    let sessions = fixture.sessions.lock().await;
    let session = sessions.get(SESSION).expect("session should remain");
    assert_eq!(session.state, CaptureState::Created);
}

#[tokio::test]
async fn select_sources_rejects_unsupported_type_mask() {
    let fixture = Fixture::new().await;
    fixture.create().await;
    let mut options = HashMap::<String, OwnedValue>::new();
    options.insert("types".into(), OwnedValue::from(4u32));
    let result = timeout(
        DEADLINE,
        fixture.client.call_method(
            Some(BACKEND),
            BASE,
            Some("org.freedesktop.impl.portal.ScreenCast"),
            "SelectSources",
            &(
                ObjectPath::try_from("/org/freedesktop/portal/desktop/request/test/select")
                    .unwrap(),
                ObjectPath::try_from(SESSION).unwrap(),
                "test.app",
                options,
            ),
        ),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(fixture.sessions.lock().await.contains_key(SESSION));
}
