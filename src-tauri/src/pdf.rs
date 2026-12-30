//! PDF export through any installed Chromium-type browser, driven over the DevTools
//! protocol. `--print-to-pdf` is not used: some browsers (Brave) never finish it.

use crate::error::{Error, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tungstenite::{protocol::WebSocketConfig, Message, WebSocket};

/// How long one browser gets to start and print.
const DEADLINE: Duration = Duration::from_secs(60);

/// Every installed browser that can print, best first.
pub fn browsers() -> Vec<PathBuf> {
    let on_path = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "brave-browser",
        "brave",
        "microsoft-edge",
        "microsoft-edge-stable",
        "vivaldi",
        "vivaldi-stable",
    ];
    let mut found: Vec<PathBuf> =
        on_path.iter().filter_map(|c| crate::ingest::which(c)).map(PathBuf::from).collect();
    // macOS and Windows browsers are not on PATH.
    if cfg!(target_os = "macos") {
        let home = std::env::var("HOME").unwrap_or_default();
        for app in ["Google Chrome", "Chromium", "Brave Browser", "Microsoft Edge", "Vivaldi"] {
            for root in ["/Applications".to_string(), format!("{home}/Applications")] {
                found.push(format!("{root}/{app}.app/Contents/MacOS/{app}").into());
            }
        }
    }
    if cfg!(windows) {
        for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            let Some(root) = std::env::var_os(root) else { continue };
            for exe in [
                r"Google\Chrome\Application\chrome.exe",
                r"Microsoft\Edge\Application\msedge.exe",
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
                r"Chromium\Application\chrome.exe",
                r"Vivaldi\Application\vivaldi.exe",
            ] {
                found.push(Path::new(&root).join(exe));
            }
        }
    }
    found.retain(|p| p.is_file());
    found
}

/// Print `html` to `dest` with the first browser that manages it. `dest` is only
/// written once a whole PDF is there.
pub fn print(html: &str, dest: &Path) -> Result<()> {
    print_with(&browsers(), html, dest, DEADLINE)
}

fn print_with(bins: &[PathBuf], html: &str, dest: &Path, limit: Duration) -> Result<()> {
    let mut why = "no Chrome, Chromium, Edge, Brave or Vivaldi was found".to_string();
    for bin in bins {
        let tmp = std::env::temp_dir().join(format!("cortex-export-{}", crate::db::new_id()));
        let pdf = run(bin, html, &tmp, Instant::now() + limit);
        let _ = std::fs::remove_dir_all(&tmp);
        match pdf {
            Ok(pdf) => {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                return Ok(std::fs::write(dest, pdf)?);
            }
            Err(e) => why = format!("{} could not print: {e}", bin.display()),
        }
    }
    Err(Error::Other(why))
}

struct Browser(Child);

impl Drop for Browser {
    /// A browser is many processes: take down the whole group, on every path.
    fn drop(&mut self) {
        crate::docling::kill_group(self.0.id());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(bin: &Path, html: &str, tmp: &Path, deadline: Instant) -> Result<Vec<u8>> {
    std::fs::create_dir_all(tmp)?;
    let page = tmp.join("doc.html");
    std::fs::write(&page, html)?;
    let profile = tmp.join("profile");
    let mut user_data = std::ffi::OsString::from("--user-data-dir=");
    user_data.push(&profile);
    let mut command = Command::new(bin);
    command
        .args([
            "--headless",
            "--disable-gpu",
            "--no-first-run",
            "--password-store=basic",
            "--disable-component-update",
            "--remote-debugging-port=0",
        ])
        .arg(user_data)
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // An AppImage points this at its own libraries, which breaks other programs.
    if std::env::var_os("APPIMAGE").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut browser = Browser(command.spawn()?);

    // The browser writes its port and address here once it listens.
    let (port, path) = loop {
        let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).unwrap_or_default();
        let mut lines = text.lines();
        if let (Some(Ok(port)), Some(path)) = (lines.next().map(str::parse::<u16>), lines.next()) {
            if path.starts_with("/devtools/") {
                break (port, path.to_string());
            }
        }
        if browser.0.try_wait()?.is_some() {
            return Err(Error::Other("it closed right away".into()));
        }
        if Instant::now() > deadline {
            return Err(Error::Other("it did not start in time".into()));
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    let stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    // The PDF arrives as one message, which can be large.
    let config = WebSocketConfig {
        max_message_size: None,
        max_frame_size: None,
        ..Default::default()
    };
    let url = format!("ws://127.0.0.1:{port}{path}");
    let (socket, _) = tungstenite::client::client_with_config(url, stream, Some(config))
        .map_err(|e| Error::Other(e.to_string()))?;
    let mut tab = Tab { socket, deadline, session: None, next: 0, loaded: false };

    let target = tab.call("Target.createTarget", json!({ "url": "about:blank" }))?;
    let attach = json!({ "targetId": target["targetId"], "flatten": true });
    let session = tab.call("Target.attachToTarget", attach)?;
    tab.session = session["sessionId"].as_str().map(String::from);
    tab.call("Page.enable", json!({}))?;
    // The page is only text and pictures.
    tab.call("Emulation.setScriptExecutionDisabled", json!({ "value": true }))?;
    let url = reqwest::Url::from_file_path(&page)
        .map_err(|_| Error::Other("bad temporary path".into()))?;
    tab.loaded = false;
    tab.call("Page.navigate", json!({ "url": url.as_str() }))?;
    // A picture from a server that does not answer must not fail the export: after a
    // while, print what is there.
    let deadline = tab.deadline;
    tab.deadline = deadline.min(Instant::now() + Duration::from_secs(10));
    while !tab.loaded && tab.read().is_ok() {}
    tab.deadline = deadline;
    if !tab.loaded {
        tab.call("Page.stopLoading", json!({}))?;
    }
    tab.call(
        "Runtime.evaluate",
        json!({ "expression": "document.fonts.ready.then(() => 1)", "awaitPromise": true }),
    )?;
    let reply = tab.call(
        "Page.printToPDF",
        json!({ "printBackground": true, "preferCSSPageSize": true }),
    )?;
    base64::engine::general_purpose::STANDARD
        .decode(reply["data"].as_str().unwrap_or_default())
        .ok()
        .filter(|pdf| pdf.starts_with(b"%PDF"))
        .ok_or_else(|| Error::Other("it returned no PDF".into()))
}

struct Tab {
    socket: WebSocket<TcpStream>,
    deadline: Instant,
    session: Option<String>,
    next: u64,
    loaded: bool,
}

impl Tab {
    fn read(&mut self) -> Result<Value> {
        loop {
            if Instant::now() > self.deadline {
                return Err(Error::Other("it did not finish in time".into()));
            }
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    let message: Value = serde_json::from_str(&text)?;
                    self.loaded |= message["method"] == "Page.loadEventFired";
                    return Ok(message);
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(Error::Other(e.to_string())),
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let mut message = json!({ "id": self.next, "method": method, "params": params });
        if let Some(session) = &self.session {
            message["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(message.to_string()))
            .map_err(|e| Error::Other(e.to_string()))?;
        loop {
            let mut reply = self.read()?;
            if reply["id"] == self.next {
                if let Some(error) = reply["error"]["message"].as_str() {
                    return Err(Error::Other(format!("{method}: {error}")));
                }
                return Ok(reply["result"].take());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cortex-pdf-{}-{name}", crate::db::new_id()))
    }

    #[cfg(unix)]
    #[test]
    fn a_browser_that_hangs_or_is_missing_leaves_the_file_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (bin, dest, pid) = (scratch("browser"), scratch("out.pdf"), scratch("pid"));
        let script = format!("#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n", pid.display());
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&dest, "old").unwrap();

        let bins = [bin.clone()];
        let error = print_with(&bins, "<p>x</p>", &dest, Duration::from_secs(1)).unwrap_err();
        assert!(error.to_string().contains("in time"), "{error}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "old");
        // its child was killed with it
        let child: i32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let alive = std::fs::read_to_string(format!("/proc/{child}/stat"))
            .is_ok_and(|stat| !stat.contains(") Z "));
        assert!(!alive, "child {child} still runs");

        let none = print_with(&[], "<p>x</p>", &dest, DEADLINE).unwrap_err();
        assert!(none.to_string().contains("was found"));
        for file in [bin, dest, pid] {
            let _ = std::fs::remove_file(file);
        }
    }

    /// Needs a real browser: `PDF_IN=page.html PDF_OUT=out.pdf cargo test -- --ignored pdf_real`.
    #[test]
    #[ignore]
    fn pdf_real() {
        let html = std::fs::read_to_string(std::env::var("PDF_IN").unwrap()).unwrap();
        print(&html, Path::new(&std::env::var("PDF_OUT").unwrap())).unwrap();
    }
}
