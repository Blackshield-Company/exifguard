use serde::Serialize;

/// Normalized tag data extracted from one image file.
///
/// This is the input to the flag-detection logic. It is deliberately
/// plain data so unit tests can construct cases directly without
/// needing real camera files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TagData {
    /// Whether any EXIF data was found at all.
    pub has_exif: bool,
    /// Software tag (EXIF tag 0x0131), e.g. "Adobe Photoshop".
    pub software: Option<String>,
    /// DateTimeOriginal (EXIF tag 0x9003), raw string "YYYY:MM:DD HH:MM:SS".
    /// This is the camera's local wall-clock time.
    pub datetime_original: Option<String>,
    /// OffsetTimeOriginal (EXIF tag 0x9011), e.g. "+02:00": the UTC offset
    /// of DateTimeOriginal, when the camera recorded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_time_original: Option<String>,
    /// File modification time as Unix epoch seconds.
    pub file_mtime: Option<i64>,
    /// Camera Make (EXIF tag 0x010F).
    pub make: Option<String>,
    /// Camera Model (EXIF tag 0x0110).
    pub model: Option<String>,
    /// Main image dimensions in pixels (width, height), from EXIF or the
    /// JPEG SOF marker.
    pub image_dimensions: Option<(u32, u32)>,
    /// Whether an embedded thumbnail (EXIF IFD1) is present.
    pub thumbnail_present: bool,
    /// Embedded thumbnail dimensions in pixels (width, height), if known.
    pub thumbnail_dimensions: Option<(u32, u32)>,
}

impl TagData {
    /// Parse the EXIF DateTimeOriginal string into Unix epoch seconds
    /// (interpreted as UTC, since EXIF carries no timezone unless
    /// OffsetTimeOriginal is set).
    pub fn datetime_original_epoch(&self) -> Option<i64> {
        let s = self.datetime_original.as_deref()?.trim().to_string();
        parse_exif_datetime(&s)
    }

    /// UTC offset of DateTimeOriginal in seconds, parsed from
    /// OffsetTimeOriginal ("+HH:MM" / "-HH:MM"). None if absent or malformed.
    pub fn offset_original_secs(&self) -> Option<i64> {
        parse_utc_offset(self.offset_time_original.as_deref()?)
    }
}

/// Parse an EXIF offset string like "+02:00" or "-05:30" into seconds east of
/// UTC. Returns None for malformed or out-of-range values.
pub fn parse_utc_offset(s: &str) -> Option<i64> {
    let s = s.trim();
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    if h > 14 || m > 59 || (h == 14 && m != 0) {
        return None;
    }
    Some(sign * (h * 3600 + m * 60))
}

/// Parse "YYYY:MM:DD HH:MM:SS" into epoch seconds (UTC assumption).
/// Returns None for malformed input. No chrono dependency — uses the
/// civil-from-days algorithm in reverse.
pub fn parse_exif_datetime(s: &str) -> Option<i64> {
    let mut parts = s.split_whitespace();
    let date = parts.next()?;
    let time = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let d: Vec<&str> = date.split(':').collect();
    let t: Vec<&str> = time.split(':').collect();
    if d.len() != 3
        || t.len() != 3
        || d[0].len() != 4
        || d[1..].iter().any(|p| p.len() != 2)
        || t.iter().any(|p| p.len() != 2)
    {
        return None;
    }
    let d: Vec<i64> = d
        .into_iter()
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let t: Vec<i64> = t
        .into_iter()
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let (y, m, day) = (d[0], d[1], d[2]);
    let (hh, mm, ss) = (t[0], t[1], t[2]);
    let days_in_month = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=9999).contains(&y)
        || !(1..=days_in_month).contains(&day)
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=60).contains(&ss)
    {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datetime_rejects_impossible_calendar_dates_and_negative_times() {
        for value in [
            "2023:02:29 00:00:00",
            "2024:02:30 00:00:00",
            "2024:04:31 00:00:00",
            "2024:01:01 -1:00:00",
            "2024:01:01 00:-1:00",
            "2024:01:01 00:00:-1",
            "999999999999999999:01:01 00:00:00",
        ] {
            assert_eq!(parse_exif_datetime(value), None, "{value}");
        }
    }

    #[test]
    fn datetime_accepts_leap_day() {
        assert_eq!(
            parse_exif_datetime("2024:02:29 23:59:59"),
            Some(1_709_251_199)
        );
    }

    #[test]
    fn utc_offset_rejects_minutes_beyond_fourteen_hours() {
        assert_eq!(parse_utc_offset("+14:00"), Some(50_400));
        assert_eq!(parse_utc_offset("-14:00"), Some(-50_400));
        assert_eq!(parse_utc_offset("+14:01"), None);
        assert_eq!(parse_utc_offset("-14:30"), None);
    }

    #[test]
    fn datetime_accepts_supported_year_boundaries() {
        assert_eq!(
            parse_exif_datetime("0001:01:01 00:00:00"),
            Some(-62_135_596_800)
        );
        assert_eq!(
            parse_exif_datetime("9999:12:31 23:59:59"),
            Some(253_402_300_799)
        );
        assert_eq!(parse_exif_datetime("0000:01:01 00:00:00"), None);
    }

    #[test]
    fn datetime_applies_gregorian_century_leap_rules() {
        assert_eq!(
            parse_exif_datetime("2000:02:29 00:00:00"),
            Some(951_782_400)
        );
        assert_eq!(
            parse_exif_datetime("2400:02:29 00:00:00"),
            Some(13_574_563_200)
        );
        assert_eq!(parse_exif_datetime("1900:02:29 00:00:00"), None);
        assert_eq!(parse_exif_datetime("2100:02:29 00:00:00"), None);
    }

    #[test]
    fn datetime_rejects_invalid_layouts_and_clock_boundaries() {
        for value in [
            "2024-01-01 00:00:00",
            "2024:1:01 00:00:00",
            "2024:01:1 00:00:00",
            "2024:01:01 0:00:00",
            "2024:01:01",
            "2024:01:01 00:00:00 extra",
            "2024:00:01 00:00:00",
            "2024:01:00 00:00:00",
            "2024:01:01 24:00:00",
            "2024:01:01 00:60:00",
            "2024:01:01 00:00:61",
        ] {
            assert_eq!(parse_exif_datetime(value), None, "{value}");
        }
    }

    #[test]
    fn utc_offset_enforces_shape_and_component_ranges() {
        assert_eq!(parse_utc_offset("  +05:45  "), Some(20_700));
        assert_eq!(parse_utc_offset("-03:30"), Some(-12_600));
        assert_eq!(parse_utc_offset("-00:00"), Some(0));
        for value in [
            "+2:00",
            "+02:0",
            "+02:00:00",
            "+0200",
            "++02:00",
            "+0a:00",
            "+02:0a",
            "+13:60",
        ] {
            assert_eq!(parse_utc_offset(value), None, "{value}");
        }
    }
}
