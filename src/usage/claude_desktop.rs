//! Reads the quota controls exposed by the signed-in Claude Desktop window.
//! This never activates the window, opens a menu, or reads account credentials.

use std::path::Path;
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone, Weekday};
use windows::core::{Interface, Result, BSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
};

use super::{UsageWindows, Window};

const SESSION_SECS: u64 = 5 * 3600;
const WEEK_SECS: u64 = 7 * 24 * 3600;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const PRIMARY_MAX_AGE: Duration = Duration::from_secs(90);
const UNKNOWN_RESET_MAX_AGE: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Sample {
    window: Window,
    observed_at: SystemTime,
    reset_label: Option<String>,
}

#[derive(Default)]
struct DesktopState {
    target: Option<(isize, u32)>,
    primary: Option<Sample>,
    weekly: Option<Sample>,
}

impl DesktopState {
    fn update_target(&mut self, target: Option<Target>) {
        let identity = target.map(|value| (value.hwnd.0 as isize, value.pid));
        if self.target != identity {
            *self = Self {
                target: identity,
                ..Self::default()
            };
        }
    }

    fn observe(previous: &mut Option<Sample>, current: Option<Sample>) {
        let Some(mut current) = current else { return };
        if let Some(previous) = previous.as_ref() {
            // A menu left open over the reset may still display its old clock
            // label and usage. Never project that same stale row a week ahead.
            if let Some(reset) = previous.window.resets_at.filter(|_| {
                previous.reset_label.is_some() && previous.reset_label == current.reset_label
            }) {
                if current.observed_at < reset {
                    // On the reset weekday the same clock stays ambiguous on
                    // every poll, even after a confirmed rollover.
                    current.window.resets_at.get_or_insert(reset);
                } else {
                    if current.window.utilization == previous.window.utilization
                        || (current.window.resets_at.is_none()
                            && current.window.utilization > previous.window.utilization)
                    {
                        return;
                    }
                    if current.window.duration_secs == Some(WEEK_SECS)
                        && current.window.resets_at.is_none()
                    {
                        current.window.resets_at = reset
                            .checked_add(Duration::from_secs(WEEK_SECS))
                            .filter(|&next| next > current.observed_at);
                    }
                }
            }
        }
        *previous = Some(current);
    }

    fn visible(sample: Option<&Sample>, now: SystemTime) -> Option<&Sample> {
        let sample = sample?;
        let age = now.duration_since(sample.observed_at).ok()?;
        let valid = match sample.window.resets_at {
            Some(reset) => now < reset,
            None => age <= UNKNOWN_RESET_MAX_AGE,
        };
        valid.then_some(sample)
    }
}

fn state() -> &'static Mutex<DesktopState> {
    static STATE: OnceLock<Mutex<DesktopState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DesktopState::default()))
}

pub fn start() {
    static START: Once = Once::new();
    START.call_once(|| {
        // Discover the app before publishing the first snapshot so callers
        // don't switch to terminal authentication while UIA is starting.
        state()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .update_target(find_target());
        std::thread::spawn(run);
    });
}

#[derive(Clone, Copy)]
pub struct DesktopReading {
    pub windows: UsageWindows,
    pub primary_at: Option<SystemTime>,
    pub weekly_at: Option<SystemTime>,
}

impl DesktopReading {
    pub fn stale_at(&self, window: Window, now: SystemTime) -> bool {
        let observed = if window.duration_secs == Some(WEEK_SECS) {
            self.weekly_at
        } else {
            self.primary_at
        };
        observed.and_then(|at| now.duration_since(at).ok()).is_some_and(|age| age > PRIMARY_MAX_AGE)
    }

    pub fn complete_and_fresh(&self, now: SystemTime) -> bool {
        [self.windows.primary, self.windows.secondary]
            .into_iter().all(|w| w.reported && !self.stale_at(w, now))
    }
}

pub fn reading() -> Option<DesktopReading> {
    start();
    let now = SystemTime::now();
    let state = state().lock().unwrap_or_else(|error| error.into_inner());
    state.target?;
    let primary = DesktopState::visible(state.primary.as_ref(), now);
    let weekly = DesktopState::visible(state.weekly.as_ref(), now);
    Some(DesktopReading {
        windows: UsageWindows {
            primary: primary.map(|sample| sample.window).unwrap_or_default(),
            secondary: weekly.map(|sample| sample.window).unwrap_or_default(),
        },
        primary_at: primary.map(|sample| sample.observed_at),
        weekly_at: weekly.map(|sample| sample.observed_at),
    })
}

pub fn read() -> Option<UsageWindows> {
    reading().map(|reading| reading.windows)
}

fn run() {
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    let mut automation = None;
    loop {
        let target = find_target();
        if target.is_some() && automation.is_none() {
            automation = Automation::new().ok();
        }
        {
            let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
            state.update_target(target);
        }
        if let Some((target, automation)) = target.zip(automation.as_ref()) {
            let now = Local::now();
            if let Ok((primary, weekly)) = automation.snapshot(target.hwnd, now) {
                let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
                DesktopState::observe(&mut state.primary, primary);
                DesktopState::observe(&mut state.weekly, weekly);
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[derive(Clone, Copy)]
struct Target {
    hwnd: HWND,
    pid: u32,
}

fn find_target() -> Option<Target> {
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let mut title = [0_u16; 24];
        let count = GetWindowTextW(hwnd, &mut title);
        if count <= 0
            || !String::from_utf16_lossy(&title[..count as usize]).eq_ignore_ascii_case("Claude")
        {
            return BOOL(1);
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && is_claude_process(pid) {
            *(data.0 as *mut Option<Target>) = Some(Target { hwnd, pid });
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut target = None;
    unsafe {
        let _ = EnumWindows(
            Some(visit),
            LPARAM((&mut target as *mut Option<Target>) as isize),
        );
    }
    target
}

fn is_claude_process(pid: u32) -> bool {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut path = [0_u16; 1024];
    let mut count = path.len() as u32;
    let result = unsafe {
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut count,
        );
        let _ = CloseHandle(process);
        result
    };
    if result.is_err() {
        return false;
    }
    let path = String::from_utf16_lossy(&path[..count as usize]).to_ascii_lowercase();
    let path = Path::new(&path);
    if path.file_name().and_then(|name| name.to_str()) != Some("claude.exe") {
        return false;
    }
    let packaged = std::env::var_os("ProgramFiles")
        .map(|library| Path::new(&library).join("WindowsApps"))
        .is_some_and(|library| {
            path.strip_prefix(library.to_string_lossy().to_ascii_lowercase())
                .ok()
                .and_then(|rest| rest.components().next())
                .and_then(|part| part.as_os_str().to_str())
                .is_some_and(|package| {
                    package.starts_with("claude_") && package.ends_with("_pzs8sxrjxfjjc")
                })
        });
    let legacy = std::env::var_os("LOCALAPPDATA").is_some_and(|local| {
        let legacy = Path::new(&local).join("AnthropicClaude");
        path.starts_with(legacy.to_string_lossy().to_ascii_lowercase())
    });
    packaged || legacy
}

struct Automation {
    client: IUIAutomation,
    targets: IUIAutomationCondition,
    resets: IUIAutomationCondition,
    progress: IUIAutomationCondition,
}

impl Automation {
    fn new() -> Result<Self> {
        unsafe {
            let client: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(settings) = client.cast::<IUIAutomation2>() {
                let _ = settings.SetAutoSetFocus(false);
                let _ = settings.SetConnectionTimeout(800);
                let _ = settings.SetTransactionTimeout(800);
            }
            let buttons = client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )?;
            let names = name_condition(&client, &["Uso:", "Usage:"], true)?;
            let button = client.CreateAndCondition(&buttons, &names)?;
            let progress = client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ProgressBarControlTypeId.0),
            )?;
            let labels = name_condition(
                &client,
                &[
                    "Limite de 5 horas",
                    "Sessão atual",
                    "5-hour limit",
                    "5 hour limit",
                    "Current session",
                    "Semanal · todos os modelos",
                    "Semanal – todos os modelos",
                    "Esta semana",
                    "Weekly · all models",
                    "Weekly – all models",
                    "Weekly - all models",
                    "This week",
                ],
                false,
            )?;
            let bars = client.CreateAndCondition(&progress, &labels)?;
            let targets = client.CreateOrCondition(&button, &bars)?;
            let text = client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_TextControlTypeId.0),
            )?;
            let reset_names = name_condition(&client, &["Redefine", "Reinicia", "Resets"], true)?;
            let resets = client.CreateAndCondition(&text, &reset_names)?;
            Ok(Self {
                client,
                targets,
                resets,
                progress,
            })
        }
    }

    fn snapshot(
        &self,
        target: HWND,
        now: DateTime<Local>,
    ) -> Result<(Option<Sample>, Option<Sample>)> {
        unsafe {
            let root = self.client.ElementFromHandle(target)?;
            let targets = root.FindAll(TreeScope_Descendants, &self.targets)?;
            let mut button = None;
            let mut weekly_button = None;
            let mut primary = Vec::new();
            let mut weekly = Vec::new();
            for index in 0..targets.Length()?.min(12) {
                let element = targets.GetElement(index)?;
                if element.CurrentIsOffscreen()?.as_bool() {
                    continue;
                }
                let name = element.CurrentName()?.to_string();
                if element.CurrentControlType()? == UIA_ButtonControlTypeId {
                    if let Some(value) = button_value(&name) {
                        button = Some(make_sample(value, SESSION_SECS, Some(&name), now));
                    } else if let Some(value) = weekly_button_value(&name) {
                        weekly_button = Some(make_sample(value, WEEK_SECS, Some(&name), now));
                    }
                    continue;
                }
                let duration = if is_week_label(&name) {
                    WEEK_SECS
                } else {
                    SESSION_SECS
                };
                let value: IUIAutomationRangeValuePattern =
                    match element.GetCurrentPatternAs(UIA_RangeValuePatternId) {
                        Ok(value) => value,
                        Err(_) => continue,
                    };
                let Some(used) = range_percent(
                    value.CurrentValue()?,
                    value.CurrentMinimum()?,
                    value.CurrentMaximum()?,
                ) else {
                    continue;
                };
                let reset = self.find_reset(&element, &root, duration, now);
                let sample = make_sample(used, duration, reset.as_deref(), now);
                if duration == WEEK_SECS {
                    weekly.push(sample);
                } else {
                    primary.push(sample);
                }
            }
            let mut primary = single_sample(&primary).or_else(|| button.clone());
            if let (Some(primary), Some(button)) = (&mut primary, button) {
                if primary.window.resets_at.is_none()
                    && primary.window.utilization == button.window.utilization
                {
                    primary.window.resets_at = button.window.resets_at;
                    primary.reset_label = button.reset_label;
                }
            }
            Ok((primary, single_sample(&weekly).or(weekly_button)))
        }
    }

    fn find_reset(
        &self,
        element: &IUIAutomationElement,
        root: &IUIAutomationElement,
        duration: u64,
        now: DateTime<Local>,
    ) -> Option<String> {
        unsafe {
            let walker = self.client.ControlViewWalker().ok()?;
            let mut ancestor = element.clone();
            for _ in 0..3 {
                ancestor = walker.GetParentElement(&ancestor).ok()?;
                if self.client.CompareElements(&ancestor, root).ok()?.as_bool() {
                    break;
                }
                let bars = ancestor
                    .FindAll(TreeScope_Descendants, &self.progress)
                    .ok()?;
                for index in 0..bars.Length().ok()? {
                    let other = bars.GetElement(index).ok()?;
                    if self.client.CompareElements(&other, element).ok()?.as_bool()
                        || other.CurrentIsOffscreen().ok()?.as_bool()
                    {
                        continue;
                    }
                    let name = normalized(&other.CurrentName().ok()?.to_string());
                    let is_competing = if duration == WEEK_SECS {
                        ["semana", "weekly", "this week"]
                            .iter()
                            .any(|v| name.contains(v))
                    } else {
                        [
                            "5 horas",
                            "5-hour",
                            "5 hour",
                            "sessão atual",
                            "current session",
                        ]
                        .iter()
                        .any(|v| name.contains(v))
                    };
                    if is_competing {
                        return None;
                    }
                }
                let candidates = ancestor.FindAll(TreeScope_Descendants, &self.resets).ok()?;
                let mut match_found = None;
                for index in 0..candidates.Length().ok()?.min(12) {
                    let label = candidates.GetElement(index).ok()?;
                    if label.CurrentIsOffscreen().ok()?.as_bool() {
                        continue;
                    }
                    let name = label.CurrentName().ok()?.to_string();
                    if reset_at(&name, duration, now).is_some() {
                        if match_found
                            .as_ref()
                            .is_some_and(|previous| *previous != name)
                        {
                            return None;
                        }
                        match_found = Some(name);
                    }
                }
                if match_found.is_some() {
                    return match_found;
                }
            }
            None
        }
    }
}

fn range_percent(value: f64, min: f64, max: f64) -> Option<f64> {
    let span = max - min;
    if !span.is_finite() || span <= 0.0 || !(min..=max).contains(&value) {
        return None;
    }
    Some((value - min) * 100.0 / span)
}

fn single_sample(samples: &[Sample]) -> Option<Sample> {
    let sample = samples.first()?;
    samples
        .iter()
        .all(|other| {
            sample.window.utilization == other.window.utilization
                && sample.window.resets_at == other.window.resets_at
        })
        .then(|| sample.clone())
}

fn name_condition(
    client: &IUIAutomation,
    names: &[&str],
    substring: bool,
) -> Result<IUIAutomationCondition> {
    unsafe {
        let flags = if substring {
            PropertyConditionFlags(
                PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
            )
        } else {
            PropertyConditionFlags_IgnoreCase
        };
        let conditions = names
            .iter()
            .map(|name| {
                client
                    .CreatePropertyConditionEx(
                        UIA_NamePropertyId,
                        &VARIANT::from(BSTR::from(*name)),
                        flags,
                    )
                    .map(Some)
            })
            .collect::<Result<Vec<_>>>()?;
        client.CreateOrConditionFromNativeArray(&conditions)
    }
}

fn normalized(text: &str) -> String {
    text.trim().to_lowercase()
}

fn is_week_label(text: &str) -> bool {
    let label = normalized(text);
    label.starts_with("semanal")
        || label.starts_with("weekly")
        || label == "esta semana"
        || label == "this week"
}

fn button_value(label: &str) -> Option<f64> {
    let name = normalized(label);
    if !(name.starts_with("uso:") || name.starts_with("usage:"))
        || !["5 horas", "5-hour", "5 hour"]
            .iter()
            .any(|marker| name.contains(marker))
    {
        return None;
    }
    percentage(&name)
}

fn weekly_button_value(label: &str) -> Option<f64> {
    let name = normalized(label);
    let body = name
        .strip_prefix("uso:")
        .or_else(|| name.strip_prefix("usage:"))?
        .trim();
    if !(body.starts_with("semanal") && body.contains("todos os modelos")
        || body.starts_with("weekly") && body.contains("all models"))
    {
        return None;
    }
    percentage(body)
}

fn percentage(name: &str) -> Option<f64> {
    let before = name.split_once('%')?.0;
    let number = before
        .trim_end()
        .rsplit(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .next()?;
    let used: f64 = number.replace(',', ".").parse().ok()?;
    (0.0..=100.0).contains(&used).then_some(used)
}

fn make_sample(value: f64, duration: u64, label: Option<&str>, now: DateTime<Local>) -> Sample {
    Sample {
        window: Window {
            utilization: value,
            resets_at: label
                .and_then(|label| reset_at(label, duration, now))
                .map(SystemTime::from),
            duration_secs: Some(duration),
            reported: true,
        },
        observed_at: SystemTime::from(now),
        reset_label: label.map(reset_text).filter(|label| !label.is_empty()),
    }
}

fn reset_text(text: &str) -> String {
    let text = normalized(text);
    ["redefine", "reinicia", "resets"]
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .map(|start| text[start..].to_owned())
        .unwrap_or_default()
}

fn weekday_word(word: &str) -> Option<Weekday> {
    use Weekday::*;
    match word {
        "seg" | "segunda" | "segunda-feira" | "mon" | "monday" => Some(Mon),
        "ter" | "terça" | "terça-feira" | "tue" | "tues" | "tuesday" => Some(Tue),
        "qua" | "quarta" | "quarta-feira" | "wed" | "wednesday" => Some(Wed),
        "qui" | "quinta" | "quinta-feira" | "thu" | "thur" | "thurs" | "thursday" => Some(Thu),
        "sex" | "sexta" | "sexta-feira" | "fri" | "friday" => Some(Fri),
        "sáb" | "sábado" | "sat" | "saturday" => Some(Sat),
        "dom" | "domingo" | "sun" | "sunday" => Some(Sun),
        _ => None,
    }
}

fn reset_at(text: &str, duration: u64, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let text = reset_text(text);
    let words: Vec<_> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .map(|word| word.trim_matches('.'))
        .filter(|word| !word.is_empty())
        .collect();
    let weekday = words.iter().find_map(|word| weekday_word(word));
    if (duration == WEEK_SECS) != weekday.is_some() {
        return None;
    }
    let clock = words.iter().enumerate().find_map(|(index, word)| {
        let (hour, minute_mark) = word.split_once(':')?;
        let mut hour = hour.parse::<u32>().ok()?;
        let digits = minute_mark.bytes().take_while(u8::is_ascii_digit).count();
        if digits != 2 {
            return None;
        }
        let minute = minute_mark[..digits].parse().ok()?;
        let period = if digits < minute_mark.len() {
            &minute_mark[digits..]
        } else {
            words.get(index + 1).copied().unwrap_or_default()
        };
        match period.replace('.', "").as_str() {
            "am" if (1..=12).contains(&hour) => hour %= 12,
            "pm" if (1..=12).contains(&hour) => hour = hour % 12 + 12,
            "am" | "pm" => return None,
            _ => {}
        }
        NaiveTime::from_hms_opt(hour, minute, 0)
    })?;
    let horizon = chrono::Duration::seconds(duration as i64 + 60);
    for offset in 0..=if weekday.is_some() { 6 } else { 1 } {
        let day = now.date_naive().checked_add_days(Days::new(offset))?;
        if weekday.is_some_and(|weekday| weekday != day.weekday()) {
            continue;
        }
        let Some(candidate) = Local.from_local_datetime(&day.and_time(clock)).single() else {
            continue;
        };
        if candidate > now && candidate - now <= horizon {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_localized_session_and_week_clocks() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 11, 9, 0, 0)
            .single()
            .unwrap();
        assert_eq!(
            button_value("Uso: 65% do limite de 5 horas e Redefine às 12:10"),
            Some(65.0)
        );
        assert_eq!(
            button_value("Usage: 65.5% of 5-hour limit and Resets at 12:10 PM"),
            Some(65.5)
        );
        assert_eq!(button_value("Usage: 27% weekly"), None);
        let weekly = "Uso: Semanal · todos os modelos: 48% e Reinicia qua., 23:00";
        assert_eq!(weekly_button_value(weekly), Some(48.));
        assert_eq!(button_value(weekly), None);
        assert_eq!(
            weekly_button_value("Usage: Weekly · all models: 45.5% and Resets Wed 11:00 PM"),
            Some(45.5)
        );
        assert_eq!(weekly_button_value("Uso: Semanal · Sonnet: 75%"), None);
        assert_eq!(weekly_button_value("Uso: Créditos de uso: 48%"), None);
        let session = Local.with_ymd_and_hms(2026, 12, 11, 12, 10, 0).single();
        let week = Local.with_ymd_and_hms(2026, 12, 16, 23, 0, 0).single();
        assert_eq!(reset_at("Redefine às 12:10", SESSION_SECS, now), session);
        assert_eq!(reset_at("Resets at 12:10 PM", SESSION_SECS, now), session);
        assert_eq!(reset_at("Reinicia qua., 23:00", WEEK_SECS, now), week);
        assert_eq!(
            reset_at("Resets Wednesday at 11:00 PM", WEEK_SECS, now),
            week
        );
        assert_eq!(reset_at("Redefine às 08:00", SESSION_SECS, now), None);
        assert_eq!(reset_at("Reinicia qua., 23:00", SESSION_SECS, now), None);
        assert_eq!(reset_at("Redefine às 12:10", WEEK_SECS, now), None);
    }

    #[test]
    fn progress_range_is_normalized_before_reporting_usage() {
        assert_eq!(range_percent(0.625, 0.0, 1.0), Some(62.5));
        assert_eq!(range_percent(62.0, 0.0, 100.0), Some(62.0));
        assert_eq!(range_percent(15.0, 10.0, 30.0), Some(25.0));
        assert_eq!(range_percent(2.0, 0.0, 1.0), None);
        assert_eq!(range_percent(0.0, 0.0, 0.0), None);
        assert_eq!(range_percent(f64::NAN, 0.0, 100.0), None);
    }

    #[test]
    fn retains_a_closed_menu_reading_with_a_stale_marker_until_reset() {
        let now = Local.with_ymd_and_hms(2026, 12, 11, 9, 0, 0).single().unwrap();
        let sample = make_sample(38.0, SESSION_SECS, Some("Redefine às 12:10"), now);
        let reset = sample.window.resets_at.unwrap();
        let reading = DesktopReading {
            windows: UsageWindows { primary: sample.window, secondary: Window::default() },
            primary_at: Some(sample.observed_at),
            weekly_at: None,
        };
        let later = sample.observed_at + Duration::from_secs(91);
        assert!(!reading.stale_at(sample.window, sample.observed_at));
        assert!(reading.stale_at(sample.window, later));
        assert_eq!(DesktopState::visible(Some(&sample), later).unwrap().window.utilization, 38.0);
        assert!(DesktopState::visible(Some(&sample), reset).is_none());
    }

    #[test]
    fn expires_old_week_without_projecting_an_unchanged_visible_row() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 11, 9, 0, 0)
            .single()
            .unwrap();
        let label = "Reinicia qua., 23:00";
        let mut weekly = Some(make_sample(27.0, WEEK_SECS, Some(label), now));
        let next = Local
            .with_ymd_and_hms(2026, 12, 16, 23, 1, 0)
            .single()
            .unwrap();
        assert_eq!(reset_at(label, WEEK_SECS, next), None);
        DesktopState::observe(
            &mut weekly,
            Some(make_sample(27.0, WEEK_SECS, Some(label), next)),
        );
        assert!(DesktopState::visible(weekly.as_ref(), SystemTime::from(next)).is_none());
        DesktopState::observe(
            &mut weekly,
            Some(make_sample(28.0, WEEK_SECS, Some(label), next)),
        );
        assert!(DesktopState::visible(weekly.as_ref(), SystemTime::from(next)).is_none());
        DesktopState::observe(
            &mut weekly,
            Some(make_sample(1.0, WEEK_SECS, Some(label), next)),
        );
        assert_eq!(
            DesktopState::visible(weekly.as_ref(), SystemTime::from(next))
                .unwrap()
                .window
                .utilization,
            1.0
        );
        let second_poll = next + chrono::Duration::seconds(1);
        DesktopState::observe(
            &mut weekly,
            Some(make_sample(2.0, WEEK_SECS, Some(label), second_poll)),
        );
        let after_close = second_poll + chrono::Duration::minutes(2);
        let visible = DesktopState::visible(weekly.as_ref(), after_close.into()).unwrap();
        assert_eq!(visible.window.utilization, 2.0);
        assert_eq!(
            visible.window.resets_at,
            Local
                .with_ymd_and_hms(2026, 12, 23, 23, 0, 0)
                .single()
                .map(SystemTime::from),
        );
    }
}
