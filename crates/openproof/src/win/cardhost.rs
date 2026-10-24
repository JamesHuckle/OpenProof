//! Runs the suggestion card helper (`openproof card`), tells it where to
//! appear and passes the user's choices back to the app.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::card::{self, CardData, Event};

struct Helper {
    child: Child,
    stdin: ChildStdin,
}

static HELPER: Mutex<Option<Helper>> = Mutex::new(None);
/// The card's size in physical pixels, as last reported by the helper.
static SIZE: Mutex<(i32, i32)> = Mutex::new((0, 0));
type Sink = Box<dyn Fn(Event) + Send>;
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// The card last shown, so a click can still be acted on when the check
/// behind it has been replaced by a newer one meanwhile.
static SHOWN: Mutex<Option<CardData>> = Mutex::new(None);

/// The card last shown, if it is the one with `id`.
pub fn shown(id: &str) -> Option<CardData> {
    SHOWN.lock().unwrap().clone().filter(|c| c.id == id)
}

/// Where Accept / Ignore / Add-to-dictionary clicks go.
pub fn on_event(f: impl Fn(Event) + Send + 'static) {
    *SINK.lock().unwrap() = Some(Box::new(f));
}

fn send(cmd: &card::Command) -> bool {
    let mut guard = HELPER.lock().unwrap();
    if guard.as_mut().is_some_and(|h| h.child.try_wait().ok().flatten().is_some()) {
        *guard = None; // it exited; start a new one
    }
    if guard.is_none() {
        if matches!(cmd, card::Command::Hide | card::Command::Quit) {
            return true;
        }
        *guard = spawn();
    }
    let Some(h) = guard.as_mut() else { return false };
    let line = serde_json::to_string(cmd).unwrap();
    if writeln!(h.stdin, "{line}").and_then(|_| h.stdin.flush()).is_err() {
        *guard = None;
        return false;
    }
    true
}

fn spawn() -> Option<Helper> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("card").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    openproof_core::process::kill_with_parent(&child);
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    std::thread::Builder::new()
        .name("openproof-card".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<Event>(&line) {
                    Ok(Event::Size { w, h }) => *SIZE.lock().unwrap() = (w, h),
                    Ok(ev) => {
                        if let Some(sink) = SINK.lock().unwrap().as_ref() {
                            sink(ev);
                        }
                    }
                    Err(_) => {}
                }
            }
        })
        .ok()?;
    Some(Helper { child, stdin })
}

/// Shows `data` just below (or above) `under`, the underlined text.
/// Returns the card's screen rectangle.
pub fn show(data: &CardData, under: RECT) -> RECT {
    let (mut w, mut h) = *SIZE.lock().unwrap();
    let (scale, work) = unsafe {
        let mon = MonitorFromRect(&under, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut info);
        (dx as f32 / 96.0, info.rcWork)
    };
    if w == 0 {
        (w, h) = ((370.0 * scale) as i32, (150.0 * scale) as i32);
    }
    let margin = (card::MARGIN * scale) as i32;
    // The card's visible edge lines up with the start of the word.
    let mut x = under.left - margin - (4.0 * scale) as i32;
    let mut y = under.bottom + (5.0 * scale) as i32 - margin;
    if y + h > work.bottom {
        y = under.top - h + margin - (2.0 * scale) as i32;
    }
    x = x.clamp(work.left - margin, (work.right - w + margin).max(work.left));
    y = y.max(work.top - margin);
    *SHOWN.lock().unwrap() = Some(data.clone());
    send(&card::Command::Show { x, y, card: data.clone() });
    RECT { left: x + margin, top: y + margin, right: x + w - margin, bottom: y + h - margin }
}

pub fn hide() {
    send(&card::Command::Hide);
}

/// Stops the helper (frees its memory), e.g. when the model unloads.
pub fn stop() {
    send(&card::Command::Quit);
    *HELPER.lock().unwrap() = None;
}
