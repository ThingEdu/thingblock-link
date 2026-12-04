//! The helper runs inside the desktop app's bundle (`Contents/MacOS/`), where macOS would list
//! any process that becomes an AppKit app as a second Dock icon of that app. It must stay a
//! background process: no Dock icon, no focus, no menu bar of its own.

#![cfg(target_os = "macos")]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Kills the helper even when an assertion fails.
struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn lsappinfo(args: &[&str]) -> String {
    let out = Command::new("lsappinfo")
        .args(args)
        .output()
        .expect("lsappinfo is part of macOS");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The `type="…"` LaunchServices reports for `pid`, once the process has registered.
fn app_type(pid: u32) -> Option<String> {
    let found = lsappinfo(&["find", &format!("pid={pid}")]);
    // `ASN:0x0-0x1a2b3c-"name":` -> `ASN:0x0-0x1a2b3c`
    let asn = found.lines().next()?.split("-\"").next()?.trim();
    if !asn.starts_with("ASN:") {
        return None;
    }
    let info = lsappinfo(&["info", "-only", "ApplicationType", asn]);
    let rest = info.split("type=\"").nth(1)?;
    Some(rest.split('"').next()?.to_string())
}

#[test]
fn helper_is_not_a_foreground_app() {
    // Without a GUI login session (CI over ssh) nothing registers with LaunchServices.
    if lsappinfo(&["list"]).trim().is_empty() {
        eprintln!("no LaunchServices session; skipping");
        return;
    }

    let helper = Helper(
        Command::new(env!("CARGO_BIN_EXE_thingblock-link"))
            .args(["--port", "38031"])
            .stdin(Stdio::piped()) // an open pipe: EOF on stdin is the helper's quit signal
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the helper"),
    );
    let pid = helper.0.id();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = None;
    while Instant::now() < deadline {
        seen = app_type(pid);
        if seen.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // Give the activation policy time to apply (it is set after the app finishes launching).
    std::thread::sleep(Duration::from_secs(2));
    let seen = app_type(pid).or(seen);

    assert_ne!(
        seen.as_deref(),
        Some("Foreground"),
        "the helper registered as a regular app (Dock icon, takes focus)"
    );
}
