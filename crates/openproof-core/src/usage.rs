//! Spend tracking: model calls, tokens and estimated cost per day, kept in
//! `usage.csv` beside the settings (one row per local day).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// US dollars per million tokens. Thinking tokens bill as output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
}

/// One day's model use.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Day {
    /// Local date, "YYYY-MM-DD".
    pub date: String,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub usd: f64,
}

const HEADER: &str = "date,calls,input_tokens,output_tokens,usd";

/// Adds each model call to the day's row in `usage.csv`.
pub struct Meter {
    path: PathBuf,
    prices: Prices,
}

/// The app, the HTTP API and the bench can all record at once.
static LOCK: Mutex<()> = Mutex::new(());

impl Meter {
    pub fn new(path: PathBuf, prices: Prices) -> Self {
        Self { path, prices }
    }

    pub fn record(&self, input_tokens: u64, output_tokens: u64) {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Re-read every time: another OpenProof process may have written since.
        let mut days = read(&self.path);
        let date = today();
        if days.last().is_none_or(|d| d.date != date) {
            days.push(Day { date, ..Default::default() });
        }
        let day = days.last_mut().unwrap();
        day.calls += 1;
        day.input_tokens += input_tokens;
        day.output_tokens += output_tokens;
        day.usd += (input_tokens as f64 * self.prices.input + output_tokens as f64 * self.prices.output) / 1e6;
        let mut out = format!("{HEADER}\n");
        for d in &days {
            out += &format!("{},{},{},{},{:.4}\n", d.date, d.calls, d.input_tokens, d.output_tokens, d.usd);
        }
        let tmp = self.path.with_extension("csv.tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// Every recorded day, oldest first.
pub fn read(path: &Path) -> Vec<Day> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(',').collect();
            Some(Day {
                date: f.first()?.to_string(),
                calls: f.get(1)?.parse().ok()?,
                input_tokens: f.get(2)?.parse().ok()?,
                output_tokens: f.get(3)?.parse().ok()?,
                usd: f.get(4)?.parse().ok()?,
            })
        })
        .collect()
}

/// "Spend today: $0.12 (340 model calls)", for the tray menu.
pub fn today_line(path: &Path) -> String {
    let day = read(path).pop().filter(|d| d.date == today()).unwrap_or_default();
    format!("Spend today: ${:.2} ({} model calls)", day.usd, day.calls)
}

/// Today's local date, "YYYY-MM-DD".
pub fn today() -> String {
    #[cfg(windows)]
    {
        let mut t = unsafe { std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>() };
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
    }
    #[cfg(not(windows))]
    {
        // UTC elsewhere; the days-to-civil conversion from Howard Hinnant.
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let z = (secs / 86400) as i64 + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
        format!("{y:04}-{m:02}-{d:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_calls_to_todays_row() {
        let dir = std::env::temp_dir().join(format!("openproof-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usage.csv");
        std::fs::write(&path, format!("{HEADER}\n2000-01-01,5,100,50,0.0010\n")).unwrap();
        let meter = Meter::new(path.clone(), Prices { input: 1.0, output: 4.0 });
        meter.record(1000, 500);
        meter.record(1000, 500);
        let days = read(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].calls, 5);
        let d = &days[1];
        assert_eq!(d.date, today());
        assert_eq!((d.calls, d.input_tokens, d.output_tokens), (2, 2000, 1000));
        assert!((d.usd - 0.006).abs() < 1e-9);
    }
}
