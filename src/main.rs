mod mango_ipc;
mod portal_config;
mod screencast;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();

    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("check") | Some("--check") => cmd_check(),
        Some("--picker") | Some("--debug-picker") => {
            #[cfg(feature = "picker")]
            {
                match screencast::run_picker_process() {
                    Some(screencast::DebugPickerChoice::Monitor(name)) => {
                        println!("M:{name}");
                    }
                    Some(screencast::DebugPickerChoice::Window(id)) => {
                        println!("W:{id}");
                    }
                    None => {
                        std::process::exit(1);
                    }
                }
                Ok(())
            }
            #[cfg(not(feature = "picker"))]
            {
                anyhow::bail!("--picker requires building with --features picker");
            }
        }
        Some(arg) => {
            anyhow::bail!(
                "unknown argument: {arg}\nusage: mango-screenshare [check|--picker|--debug-picker]"
            );
        }
        None => run_portal(),
    }
}

fn cmd_check() -> anyhow::Result<()> {
    println!("mango-screenshare check\n");

    print!("mango IPC ... ");
    match mango_ipc::focused_output_name() {
        Ok(name) => println!("OK (focused monitor: {name})"),
        Err(e) => println!("FAIL: {e}"),
    }

    print!("capture targets ... ");
    let outputs = mango_ipc::list_outputs();
    let windows = mango_ipc::list_windows();
    match (outputs, windows) {
        (Ok(outputs), Ok(windows)) => {
            println!(
                "OK ({} monitor(s), {} window(s))",
                outputs.len(),
                windows.len()
            )
        }
        (Err(e), _) | (_, Err(e)) => println!("FAIL: {e}"),
    }

    print!("portal backend ... ");
    let out = std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--dest=org.freedesktop.DBus",
            "--type=method_call",
            "--print-reply",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.NameHasOwner",
            "string:org.freedesktop.impl.portal.desktop.mango",
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            if stdout.contains("boolean true") {
                println!("OK");
            } else {
                println!("WARN: not on bus");
            }
        }
        _ => println!("WARN: dbus-send failed"),
    }

    print!("portal preference ... ");
    if portal_config::screencast_preference_configured() {
        println!("OK (ScreenCast includes mango)");
    } else {
        println!("WARN: add ScreenCast=mango to mango-portals.conf");
    }

    println!();
    Ok(())
}

#[tokio::main]
async fn run_portal() -> anyhow::Result<()> {
    tracing::info!("starting mango-screenshare");
    tracing::debug!("stale sessions from previous instance will be dropped");

    let conn = zbus::connection::Builder::session()?.build().await?;
    screencast::register(&conn).await?;

    conn.request_name("org.freedesktop.impl.portal.desktop.mango")
        .await?;

    tracing::info!("listening on org.freedesktop.impl.portal.desktop.mango");

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(86400)).await;
    }
}
