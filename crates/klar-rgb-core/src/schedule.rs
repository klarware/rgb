//! Time-based profile scheduling with a pure, mock-testable core and thin OS local-time lookup.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScheduleEntry {
    pub hour: u8,
    pub minute: u8,
    pub profile: String,
}

impl ScheduleEntry {
    pub fn time_label(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

/// Parse `"HH:MM"` or `"H:MM"` (24-hour clock) into `(hour, minute)`.
pub fn parse_hhmm(raw: &str) -> Option<(u8, u8)> {
    let trimmed = raw.trim();
    let (h_str, m_str) = trimmed.split_once(':')?;
    if h_str.is_empty() || m_str.len() != 2 {
        return None;
    }
    let hour: u8 = h_str.parse().ok()?;
    let minute: u8 = m_str.parse().ok()?;
    if hour < 24 && minute < 60 {
        Some((hour, minute))
    } else {
        None
    }
}

/// Find the effective schedule entry for `(hour, minute)` — the latest rule at or before
/// the current time, wrapping around midnight to the previous night's latest rule if needed.
pub fn active_schedule_at(
    schedules: &[ScheduleEntry],
    hour: u8,
    minute: u8,
) -> Option<&ScheduleEntry> {
    if schedules.is_empty() {
        return None;
    }
    let now = (hour, minute);
    schedules
        .iter()
        .filter(|e| (e.hour, e.minute) <= now)
        .max_by_key(|e| (e.hour, e.minute))
        .or_else(|| schedules.iter().max_by_key(|e| (e.hour, e.minute)))
}

/// Stateful transition tracker that fires only when a scheduled boundary is crossed
/// (including single-rule schedules and sleep/wake catch-up), so manual profile switches
/// between scheduled boundaries are never overwritten.
#[derive(Debug, Default)]
pub struct ProfileScheduler {
    last_hm: Option<(u8, u8)>,
}

impl ProfileScheduler {
    /// Seed with the current local time at startup so launching the app does not
    /// immediately override the user's restored profile.
    pub fn new_seeded(_schedules: &[ScheduleEntry], now: Option<(u8, u8)>) -> Self {
        Self { last_hm: now }
    }

    /// Currently effective rule for diagnostic logging.
    pub fn effective<'a>(&self, schedules: &'a [ScheduleEntry]) -> Option<&'a ScheduleEntry> {
        let (h, m) = self.last_hm?;
        active_schedule_at(schedules, h, m)
    }

    /// Re-seed after the user edits the schedule list.
    pub fn resync(&mut self, _schedules: &[ScheduleEntry], now: Option<(u8, u8)>) {
        self.last_hm = now;
    }

    /// Check the current local `(hour, minute)`. Returns `Some(profile_name)` when one or
    /// more scheduled boundaries were crossed since the last poll (including midnight wrap
    /// and wake-from-sleep catch-up), even when only a single schedule rule exists.
    pub fn poll(&mut self, schedules: &[ScheduleEntry], now: (u8, u8)) -> Option<String> {
        let Some(prev) = self.last_hm else {
            self.last_hm = Some(now);
            return None;
        };
        if prev == now || schedules.is_empty() {
            return None;
        }
        self.last_hm = Some(now);

        let prev_min = u16::from(prev.0) * 60 + u16::from(prev.1);
        let now_min = u16::from(now.0) * 60 + u16::from(now.1);

        // Find any rule strictly in the half-open interval (prev_min, now_min] (mod 1440),
        // picking the one closest to `now_min` (handles sleep/wake skipping multiple rules).
        schedules
            .iter()
            .filter_map(|e| {
                let rule_min = u16::from(e.hour) * 60 + u16::from(e.minute);
                let dist_from_prev = if rule_min > prev_min {
                    rule_min - prev_min
                } else {
                    1440 - prev_min + rule_min
                };
                let elapsed = if now_min > prev_min {
                    now_min - prev_min
                } else {
                    1440 - prev_min + now_min
                };
                if dist_from_prev <= elapsed {
                    Some((dist_from_prev, e))
                } else {
                    None
                }
            })
            .max_by_key(|(dist, _)| *dist)
            .map(|(_, e)| e.profile.clone())
    }
}

/// Current local wall-clock `(hour, minute)` in 24-hour format (DST-aware).
pub fn local_time_hm() -> Option<(u8, u8)> {
    imp::local_time_hm()
}

#[cfg(target_os = "windows")]
mod imp {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }

    pub fn local_time_hm() -> Option<(u8, u8)> {
        let mut st = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        // SAFETY: Valid stack-allocated SYSTEMTIME pointer passed to Win32 GetLocalTime.
        unsafe { GetLocalTime(&mut st) };
        Some((st.hour as u8, st.minute as u8))
    }
}

#[cfg(unix)]
mod imp {
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: isize,
        tm_zone: *const i8,
    }

    unsafe extern "C" {
        fn time(tloc: *mut i64) -> i64;
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    }

    pub fn local_time_hm() -> Option<(u8, u8)> {
        // SAFETY: Standard POSIX time() and re-entrant localtime_r() with valid stack pointers.
        unsafe {
            let now = time(std::ptr::null_mut());
            let mut tm: Tm = std::mem::zeroed();
            if localtime_r(&now, &mut tm).is_null() {
                return None;
            }
            Some((tm.tm_hour as u8, tm.tm_min as u8))
        }
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
mod imp {
    pub fn local_time_hm() -> Option<(u8, u8)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(hour: u8, minute: u8, profile: &str) -> ScheduleEntry {
        ScheduleEntry {
            hour,
            minute,
            profile: profile.to_owned(),
        }
    }

    #[test]
    fn parse_hhmm_validates_24h_times() {
        assert_eq!(parse_hhmm("00:00"), Some((0, 0)));
        assert_eq!(parse_hhmm("7:30"), Some((7, 30)));
        assert_eq!(parse_hhmm(" 23:59 "), Some((23, 59)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(parse_hhmm("12:5"), None);
        assert_eq!(parse_hhmm("noon"), None);
    }

    #[test]
    fn scheduler_wraps_midnight_and_respects_manual_overrides() {
        let rules = vec![
            entry(7, 30, "Work"),
            entry(18, 0, "Gaming"),
            entry(23, 0, "Off"),
        ];

        // 01:00 wraps around to previous night's 23:00 -> Off
        assert_eq!(
            active_schedule_at(&rules, 1, 0).map(|e| e.profile.as_str()),
            Some("Off")
        );

        // Seed at 22:55 (effective = Gaming); polling at 22:59 does not re-trigger
        let mut sched = ProfileScheduler::new_seeded(&rules, Some((22, 55)));
        assert_eq!(sched.poll(&rules, (22, 59)), None);

        // Crossing 23:00 triggers Off once
        assert_eq!(sched.poll(&rules, (23, 0)), Some("Off".to_owned()));
        // Subsequent minutes don't fight manual switches
        assert_eq!(sched.poll(&rules, (23, 1)), None);
        assert_eq!(sched.poll(&rules, (2, 15)), None);

        // Waking from sleep at 08:15 catches up to 07:30 -> Work
        assert_eq!(sched.poll(&rules, (8, 15)), Some("Work".to_owned()));
        assert_eq!(sched.poll(&rules, (8, 16)), None);
    }

    #[test]
    fn single_rule_scheduler_fires_daily_at_boundary() {
        let rules = vec![entry(23, 0, "Off")];
        let mut sched = ProfileScheduler::new_seeded(&rules, Some((22, 59)));
        assert_eq!(sched.poll(&rules, (22, 59)), None);
        assert_eq!(sched.poll(&rules, (23, 0)), Some("Off".to_owned()));
        assert_eq!(sched.poll(&rules, (23, 1)), None);
        // Midnight wrap -> still doesn't fire until next 23:00
        assert_eq!(sched.poll(&rules, (0, 30)), None);
        assert_eq!(sched.poll(&rules, (22, 59)), None);
        assert_eq!(sched.poll(&rules, (23, 0)), Some("Off".to_owned()));
    }
}
