//! PDF reading with Docling: runs the bundled `tools/pdf/pdf_notes.py --json` through
//! uv, with progress and cancel. Its text keeps a form feed after each page, so that
//! citations get page numbers the same way as with pdftotext.

use crate::error::{Error, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

#[derive(Deserialize)]
pub struct Block {
    pub page: u32,
    #[serde(default)]
    pub heading: u32,
    pub text: String,
}

#[derive(Deserialize)]
pub struct Chapter {
    pub title: String,
    pub first: u32,
    pub last: u32,
    pub blocks: Vec<Block>,
}

#[derive(Debug)]
pub enum Failure {
    Cancelled,
    /// Why, in words for the user. The caller falls back to pdftotext.
    Failed(String),
}

// ---------------------------------------------------------------- jobs

#[derive(Default)]
struct Job {
    cancel: Arc<AtomicBool>,
    pid: Option<u32>,
}

static JOBS: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

fn jobs() -> std::sync::MutexGuard<'static, HashMap<String, Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A conversion that can be cancelled for as long as this value lives.
pub struct Handle {
    key: String,
    cancel: Arc<AtomicBool>,
}

impl Handle {
    pub fn new(key: &str) -> Self {
        let cancel = jobs().entry(key.to_string()).or_default().cancel.clone();
        Handle { key: key.to_string(), cancel }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        jobs().remove(&self.key);
    }
}

pub fn cancel(key: &str) {
    if let Some(job) = jobs().get(key) {
        job.cancel.store(true, Ordering::SeqCst);
    }
}

/// On exit: the processes have their own group and would otherwise keep running.
pub fn cancel_all() {
    for job in jobs().values() {
        job.cancel.store(true, Ordering::SeqCst);
        if let Some(pid) = job.pid {
            kill_group(pid);
        }
    }
}

/// uv, Python and Docling's own worker share one process group.
pub(crate) fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).status();
}

// ---------------------------------------------------------------- the run

pub struct Setup {
    pub uv: String,
    /// Folder holding the script and its lock file.
    pub script_dir: PathBuf,
    /// Finished page batches are kept here, so a cancelled book continues where it was.
    pub work_dir: PathBuf,
    pub offline: bool,
}

/// Read a PDF, or only its pages `range`, into chapters.
pub fn convert(
    setup: &Setup,
    pdf: &Path,
    range: Option<(u32, u32)>,
    job: &Handle,
    progress: &dyn Fn(&str),
) -> std::result::Result<Vec<Chapter>, Failure> {
    let failed = |e: std::io::Error| Failure::Failed(e.to_string());
    // Docling needs a lot of memory: one PDF at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = loop {
        if job.cancelled() {
            return Err(Failure::Cancelled);
        }
        match ONE_AT_A_TIME.try_lock() {
            Ok(turn) => break turn,
            Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                progress("waiting for another PDF to finish");
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    };
    progress("starting Docling (the first run installs about 6 GB)");
    let pdf = std::fs::canonicalize(pdf).map_err(failed)?;
    let mut command = Command::new(&setup.uv);
    command
        .args(["run", "--locked", "--script"])
        .arg(setup.script_dir.join("pdf_notes.py"))
        .args(["--json", "--out"])
        .arg(&setup.work_dir);
    if let Some((first, last)) = range {
        command.args(["--pages", &format!("{first}-{last}")]);
    }
    command
        .arg("--")
        .arg(pdf)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // An AppImage points this at its own libraries, which breaks other programs.
    if std::env::var_os("APPIMAGE").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
    }
    if setup.offline {
        command.env("UV_OFFLINE", "1").env("HF_HUB_OFFLINE", "1");
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(failed)?;
    if let Some(entry) = jobs().get_mut(&job.key) {
        entry.pid = Some(child.id());
    }
    let out = watch(&mut child, job, progress);
    if let Some(entry) = jobs().get_mut(&job.key) {
        entry.pid = None;
    }
    let out = out?;
    #[derive(Deserialize)]
    struct Reply {
        chapters: Vec<Chapter>,
    }
    serde_json::from_slice::<Reply>(&out)
        .map(|r| r.chapters)
        .ok()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| Failure::Failed("Docling returned no readable text".into()))
}

/// Pass progress on and return what the process printed, unless cancelled or failed.
fn watch(
    child: &mut Child,
    job: &Handle,
    progress: &dyn Fn(&str),
) -> std::result::Result<Vec<u8>, Failure> {
    // Both pipes are drained while the process runs, or a full one would stall it.
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let stderr = child.stderr.take().expect("piped");
    let (send, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).split(b'\n').map_while(|l| l.ok()) {
            let _ = send.send(String::from_utf8_lossy(&line).trim().to_string());
        }
    });
    let mut last = String::new();
    let mut note = |line: String| {
        if !line.is_empty() {
            progress(&line.chars().take(120).collect::<String>());
            last = line;
        }
    };
    let status = loop {
        if job.cancelled() {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::Cancelled);
        }
        if let Ok(line) = lines.recv_timeout(Duration::from_millis(200)) {
            note(line);
        }
        if let Some(status) = child.try_wait().map_err(|e| Failure::Failed(e.to_string()))? {
            break status;
        }
    };
    // The last line is the reason shown to the user: wait for the pipe to close.
    while let Ok(line) = lines.recv_timeout(Duration::from_secs(2)) {
        note(line);
    }
    if !status.success() {
        let why: String = last.trim_start_matches("Stopped: ").chars().take(300).collect();
        return Err(Failure::Failed(if why.is_empty() { status.to_string() } else { why }));
    }
    reader.join().map_err(|_| Failure::Failed("could not read Docling's answer".into()))
}

/// Copy the bundled script and lock file to a place that stays put. An AppImage mounts
/// at a new path on every start, and uv keys its environment on the script's path.
pub fn install_script(resources: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for name in ["pdf_notes.py", "pdf_notes.py.lock"] {
        // Written aside and renamed: uv may be reading the old one for another PDF.
        let part = to.join(format!("{name}.{}", crate::db::new_id()));
        std::fs::copy(resources.join(name), &part)
            .and_then(|_| std::fs::rename(&part, to.join(name)))
            .map_err(|e| Error::Other(format!("the bundled PDF tool is missing ({name}): {e}")))?;
    }
    Ok(())
}

// ---------------------------------------------------------------- text and pages

/// The chapters' text with a form feed after every page, counted from page 1 of the
/// PDF: pages before and between the chapters are left empty.
pub fn page_text(chapters: &[Chapter]) -> String {
    let mut pages: std::collections::BTreeMap<u32, Vec<String>> = Default::default();
    for block in chapters.iter().flat_map(|c| &c.blocks) {
        let text = block.text.replace('\x0c', "\n");
        pages.entry(block.page.max(1)).or_default().push(if block.heading > 0 {
            format!("{} {text}", "#".repeat(block.heading.min(4) as usize))
        } else {
            text
        });
    }
    let last = pages.keys().next_back().copied().unwrap_or(0);
    (1..=last)
        .map(|n| format!("{}\n\x0c", pages.get(&n).map(|p| p.join("\n\n")).unwrap_or_default()))
        .collect()
}

/// Blank every page outside `first..=last`, keeping the numbering. None when the text
/// has no page breaks, so pages cannot be told apart.
pub fn only_pages(text: &str, (first, last): (u32, u32)) -> Option<String> {
    let cut: Option<String> = text.contains('\x0c').then(|| {
        text.split('\x0c')
            .take(last as usize)
            .enumerate()
            .map(|(i, page)| if i as u32 + 1 >= first { page } else { "" })
            .map(|page| format!("{page}\x0c"))
            .collect()
    });
    cut.filter(|t| !t.trim().is_empty())
}

/// A chapter source's origin is the book's path and its pages, `…/book.pdf#pages=4-9`.
pub fn chapter_origin(path: &str, first: u32, last: u32) -> String {
    format!("{path}#pages={first}-{last}")
}

pub fn pages_of(origin: &str) -> Option<(u32, u32)> {
    let (first, last) = origin.rsplit_once("#pages=")?.1.split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(first: u32, blocks: &[(u32, u32, &str)]) -> Chapter {
        let blocks = blocks
            .iter()
            .map(|&(page, heading, text)| Block { page, heading, text: text.into() })
            .collect();
        Chapter { title: "T".into(), first, last: first + 1, blocks }
    }

    #[test]
    fn text_keeps_the_pdf_page_numbers() {
        let text = page_text(&[chapter(3, &[(3, 1, "Head"), (3, 0, "body"), (4, 0, "next")])]);
        assert_eq!(text, "\n\x0c\n\x0c# Head\n\nbody\n\x0cnext\n\x0c");
        let (chunks, locs) = crate::ingest::chunk_source("pdf", &text);
        assert_eq!(chunks.len(), 2);
        assert_eq!(locs, [Some("p.3".into()), Some("p.4".into())]);
    }

    #[test]
    fn a_chapter_can_be_cut_out_again() {
        let cut = only_pages("a\x0cb\x0cc\x0cd\x0c", (2, 3)).unwrap();
        assert_eq!(cut, "\x0cb\x0cc\x0c");
        assert!(only_pages("no page breaks", (2, 3)).is_none());
        assert!(only_pages("a\x0c \x0c", (2, 2)).is_none());
        assert_eq!(pages_of(&chapter_origin("/a#b.pdf", 2, 30)), Some((2, 30)));
        assert_eq!(pages_of("/plain.pdf"), None);
    }

    /// A stand-in for uv, so no Docling is needed.
    #[cfg(unix)]
    fn fake_uv(script: &str) -> (Setup, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cortex-uv-{}", crate::db::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let uv = dir.join("uv");
        std::fs::write(&uv, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.join("a.pdf"), "x").unwrap();
        let setup = Setup {
            uv: uv.to_string_lossy().into_owned(),
            script_dir: dir.clone(),
            work_dir: dir.join("work"),
            offline: false,
        };
        (setup, dir)
    }

    #[cfg(unix)]
    #[test]
    fn runs_reports_fails_and_cancels() {
        let run = |script: &str, key: &str, progress: &dyn Fn(&str)| {
            let (setup, dir) = fake_uv(script);
            let job = Handle::new(key);
            let got = convert(&setup, &dir.join("a.pdf"), Some((1, 2)), &job, progress);
            let _ = std::fs::remove_dir_all(dir);
            got
        };
        let seen = Mutex::new(Vec::new());
        let got = run(
            r#"case "$*" in *"--pages 1-2 -- /"*) ;; *) exit 3 ;; esac
               echo "reading p. 1 ..." >&2
               echo '{"chapters":[{"title":"","first":1,"last":2,"blocks":[{"page":1,"heading":0,"text":"hi"}]}]}'"#,
            "ok",
            &|line| seen.lock().unwrap().push(line.to_string()),
        );
        assert_eq!(got.unwrap()[0].blocks[0].text, "hi");
        let seen = seen.into_inner().unwrap().join("\n");
        assert!(seen.contains("reading p. 1"), "{seen}");

        let got = run("echo 'Stopped: 3 pages could not be read.' >&2; exit 2", "bad", &|_| {});
        assert!(matches!(got, Err(Failure::Failed(why)) if why.starts_with("3 pages")));

        // cancel kills the children too, or the sleep would hold the pipes open
        let got = run("echo started >&2; sleep 30 & wait", "stop", &|line| {
            if line == "started" {
                cancel("stop");
            }
        });
        assert!(matches!(got, Err(Failure::Cancelled)));
    }
}
