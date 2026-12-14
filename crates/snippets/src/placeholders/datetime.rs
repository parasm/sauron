//! Date offsets and an LDML (Unicode date pattern) formatter with English names.

use chrono::{DateTime, Datelike, FixedOffset, Local, Months, NaiveDateTime, TimeDelta, TimeZone, Timelike};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateKind {
    Date,
    Time,
    DateTime,
    Day,
}

/// A calendar offset. Years are folded into months, days and hours into minutes; months are applied
/// first (clamping to the end of the month), then minutes, all on local wall-clock time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DateOffset {
    months: i64,
    minutes: i64,
}

impl DateOffset {
    /// Parses `"+2y +5M -3d +1h +30m"`. A missing sign means `+`; no space is allowed after a sign.
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let mut off = Self::default();
        let mut chars = s.chars().peekable();
        loop {
            while chars.next_if(|c| c.is_whitespace()).is_some() {}
            let Some(&first) = chars.peek() else { break };
            let sign: i64 = match first {
                '+' => {
                    chars.next();
                    1
                }
                '-' => {
                    chars.next();
                    -1
                }
                _ => 1,
            };
            let mut n: i64 = 0;
            let mut digits = 0;
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                n = n.checked_mul(10)?.checked_add(i64::from(d.to_digit(10)?))?;
                digits += 1;
                if digits > 9 {
                    return None;
                }
            }
            if digits == 0 {
                return None;
            }
            let v = sign * n;
            match chars.next()? {
                'm' => off.minutes = off.minutes.checked_add(v)?,
                'h' => off.minutes = off.minutes.checked_add(v.checked_mul(60)?)?,
                'd' => off.minutes = off.minutes.checked_add(v.checked_mul(1440)?)?,
                'M' => off.months = off.months.checked_add(v)?,
                'y' => off.months = off.months.checked_add(v.checked_mul(12)?)?,
                _ => return None,
            }
        }
        Some(off)
    }

    fn is_zero(&self) -> bool {
        self.months == 0 && self.minutes == 0
    }

    fn shift(&self, t: NaiveDateTime) -> Option<NaiveDateTime> {
        let months = Months::new(u32::try_from(self.months.unsigned_abs()).ok()?);
        let t = if self.months >= 0 { t.checked_add_months(months)? } else { t.checked_sub_months(months)? };
        t.checked_add_signed(TimeDelta::try_minutes(self.minutes)?)
    }
}

/// Applies `off` to `now`. Out-of-range results fall back to `now`.
pub(crate) fn apply(now: DateTime<FixedOffset>, off: DateOffset, local_time_zone: bool) -> DateTime<FixedOffset> {
    if off.is_zero() {
        return now;
    }
    let Some(shifted) = off.shift(now.naive_local()) else {
        log::debug!("date offset out of range; using the current time");
        return now;
    };
    if local_time_zone && let Some(t) = Local.from_local_datetime(&shifted).earliest() {
        return t.fixed_offset();
    }
    now.offset().from_local_datetime(&shifted).single().unwrap_or(now)
}

/// Renders a date placeholder: `format` if given, else the (locale-dependent) default.
pub(crate) fn render(
    now: DateTime<FixedOffset>,
    local_time_zone: bool,
    kind: DateKind,
    offset: DateOffset,
    format: Option<&str>,
    locale: Option<&str>,
) -> String {
    let t = apply(now, offset, local_time_zone);
    if let Some(pattern) = format {
        return format_with(&t, pattern, false);
    }
    let locale = locale.unwrap_or("").to_ascii_lowercase();
    let us = locale.starts_with("en-us");
    let hour24 = locale.contains("-hc-h23") || locale.contains("-hc-h24");
    let date = if us { "MMM d, yyyy" } else { "d MMM yyyy" };
    let time = if hour24 { "HH:mm" } else { "h:mm a" };
    // Raycast's defaults use lower-case am/pm ("3:05 pm"); US style uses "3:05 PM".
    let lower = !us;
    match kind {
        DateKind::Date => format_with(&t, date, lower),
        DateKind::Time => format_with(&t, time, lower),
        DateKind::DateTime => format_with(&t, &format!("{date} 'at' {time}"), lower),
        DateKind::Day => format_with(&t, "EEEE", lower),
    }
}

/// Formats `t` with an LDML date pattern, English names.
///
/// Supported fields (count = number of repeated letters):
///
/// | Letter | Meaning | Examples |
/// |---|---|---|
/// | `G` | era | `AD` (1–3), `Anno Domini` (4), `A` (5) |
/// | `y` `u` | year | `2022` (1), `22` (2), zero-padded to the count otherwise |
/// | `Y` | ISO week-based year | as `y` |
/// | `Q` `q` | quarter | `2`, `02`, `Q2`, `2nd quarter` |
/// | `M` `L` | month | `6`, `06`, `Jun`, `June`, `J` |
/// | `w` | ISO week of year | `22`, `05` |
/// | `d` | day of month | `1`, `01` |
/// | `D` | day of year | `152`, padded to the count |
/// | `F` | day of week in month | `1` |
/// | `E` | weekday | `Wed` (1–3), `Wednesday` (4), `W` (5), `We` (6) |
/// | `e` `c` | local weekday | `4`/`04` (Sunday = 1), else as `E` |
/// | `a` | period | `AM`/`PM` (1–4), `a`/`p` (5) |
/// | `h` `H` `K` `k` | hour 1–12, 0–23, 0–11, 1–24 | `6`, `06`, `18` |
/// | `m` `s` | minute, second | `5`, `05` |
/// | `S` | fractional seconds | `SSS` = milliseconds |
/// | `A` | milliseconds in day | |
/// | `Z` | zone | `+0100` (1–3), `GMT+01:00` (4), `+01:00` / `Z` (5) |
/// | `O` | zone | `GMT+1` (1), `GMT+01:00` (4) |
/// | `X` `x` | ISO zone | `+01`, `+0100`, `+01:00`; `X` prints `Z` for UTC |
/// | `z` `v` `V` | zone name | no zone names are bundled: `GMT+1` (1–3), `GMT+01:00` (4+) |
///
/// Text in single quotes is literal (`'T'`), `''` is a single quote, any other non-letter is literal,
/// and unsupported letters are copied through unchanged.
pub fn format_date(t: &DateTime<FixedOffset>, pattern: &str) -> String {
    format_with(t, pattern, false)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

fn format_with(t: &DateTime<FixedOffset>, pattern: &str, lower_period: bool) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() {
            let mut n = 1;
            while chars.get(i + n) == Some(&c) {
                n += 1;
            }
            field(&mut out, t, c, n, lower_period);
            i += n;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn pad(out: &mut String, value: i64, width: usize) {
    if value < 0 {
        out.push('-');
    }
    out.push_str(&format!("{:0width$}", value.unsigned_abs()));
}

fn year(out: &mut String, y: i32, n: usize) {
    if n == 2 {
        pad(out, i64::from(y.rem_euclid(100)), 2);
    } else {
        pad(out, i64::from(y), n);
    }
}

fn weekday_name(out: &mut String, idx: usize, n: usize) {
    let name = WEEKDAYS[idx];
    match n {
        4 => out.push_str(name),
        5 => out.push_str(&name[..1]),
        6 => out.push_str(&name[..2]),
        _ => out.push_str(&name[..3]),
    }
}

/// (sign, hours, minutes) of the UTC offset.
fn zone_parts(t: &DateTime<FixedOffset>) -> (char, u32, u32) {
    let secs = t.offset().local_minus_utc();
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.unsigned_abs();
    (sign, abs / 3600, (abs % 3600) / 60)
}

fn zone_gmt_short(out: &mut String, t: &DateTime<FixedOffset>) {
    let (sign, h, m) = zone_parts(t);
    out.push_str("GMT");
    if h != 0 || m != 0 {
        out.push_str(&format!("{sign}{h}"));
        if m != 0 {
            out.push_str(&format!(":{m:02}"));
        }
    }
}

fn zone_gmt_long(out: &mut String, t: &DateTime<FixedOffset>) {
    let (sign, h, m) = zone_parts(t);
    out.push_str("GMT");
    if h != 0 || m != 0 {
        out.push_str(&format!("{sign}{h:02}:{m:02}"));
    }
}

fn field(out: &mut String, t: &DateTime<FixedOffset>, letter: char, n: usize, lower_period: bool) {
    let hour = t.hour();
    match letter {
        'G' => {
            let ad = t.year() > 0;
            out.push_str(match (n, ad) {
                (4, true) => "Anno Domini",
                (4, false) => "Before Christ",
                (5, true) => "A",
                (5, false) => "B",
                (_, true) => "AD",
                (_, false) => "BC",
            });
        }
        'y' | 'u' => year(out, t.year(), n),
        'Y' => year(out, t.iso_week().year(), n),
        'Q' | 'q' => {
            let q = t.month0() / 3 + 1;
            match n {
                1 => pad(out, i64::from(q), 1),
                2 => pad(out, i64::from(q), 2),
                3 => out.push_str(&format!("Q{q}")),
                4 => out.push_str(["1st quarter", "2nd quarter", "3rd quarter", "4th quarter"][q as usize - 1]),
                _ => pad(out, i64::from(q), 1),
            }
        }
        'M' | 'L' => {
            let name = MONTHS[t.month0() as usize];
            match n {
                1 | 2 => pad(out, i64::from(t.month()), n),
                3 => out.push_str(&name[..3]),
                4 => out.push_str(name),
                _ => out.push_str(&name[..1]),
            }
        }
        'w' => pad(out, i64::from(t.iso_week().week()), n.min(2)),
        'd' => pad(out, i64::from(t.day()), n.min(2)),
        'D' => pad(out, i64::from(t.ordinal()), n.min(3)),
        'F' => pad(out, i64::from(t.day0() / 7 + 1), 1),
        'E' => weekday_name(out, t.weekday().num_days_from_monday() as usize, n),
        'e' | 'c' => {
            if n <= 2 {
                pad(out, i64::from(t.weekday().number_from_sunday()), n);
            } else {
                weekday_name(out, t.weekday().num_days_from_monday() as usize, n);
            }
        }
        'a' => {
            let pm = hour >= 12;
            let s = match (n >= 5, pm) {
                (true, false) => "a",
                (true, true) => "p",
                (false, false) => "AM",
                (false, true) => "PM",
            };
            if lower_period {
                out.push_str(&s.to_ascii_lowercase());
            } else {
                out.push_str(s);
            }
        }
        'h' => pad(out, i64::from(if hour.is_multiple_of(12) { 12 } else { hour % 12 }), n.min(2)),
        'H' => pad(out, i64::from(hour), n.min(2)),
        'K' => pad(out, i64::from(hour % 12), n.min(2)),
        'k' => pad(out, i64::from(if hour == 0 { 24 } else { hour }), n.min(2)),
        'm' => pad(out, i64::from(t.minute()), n.min(2)),
        's' => pad(out, i64::from(t.second()), n.min(2)),
        'S' => {
            let digits = format!("{:09}", t.nanosecond() % 1_000_000_000);
            out.push_str(&digits[..n.min(9)]);
            for _ in 9..n {
                out.push('0');
            }
        }
        'A' => {
            let ms =
                i64::from(t.num_seconds_from_midnight()) * 1000 + i64::from(t.nanosecond() % 1_000_000_000) / 1_000_000;
            pad(out, ms, n);
        }
        'Z' => {
            let (sign, h, m) = zone_parts(t);
            match n {
                1..=3 => out.push_str(&format!("{sign}{h:02}{m:02}")),
                4 => zone_gmt_long(out, t),
                _ if h == 0 && m == 0 => out.push('Z'),
                _ => out.push_str(&format!("{sign}{h:02}:{m:02}")),
            }
        }
        'O' => {
            if n >= 4 {
                zone_gmt_long(out, t);
            } else {
                zone_gmt_short(out, t);
            }
        }
        'z' | 'v' | 'V' => {
            if n >= 4 {
                zone_gmt_long(out, t);
            } else {
                zone_gmt_short(out, t);
            }
        }
        'X' | 'x' => {
            let (sign, h, m) = zone_parts(t);
            if letter == 'X' && h == 0 && m == 0 {
                out.push('Z');
                return;
            }
            match n {
                1 if m == 0 => out.push_str(&format!("{sign}{h:02}")),
                1 | 2 | 4 => out.push_str(&format!("{sign}{h:02}{m:02}")),
                _ => out.push_str(&format!("{sign}{h:02}:{m:02}")),
            }
        }
        _ => {
            for _ in 0..n {
                out.push(letter);
            }
        }
    }
}
