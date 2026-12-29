use crate::tags::TagData;
use serde::Serialize;
use std::fmt;

/// Stable machine-readable codes for each finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FlagCode {
    #[serde(rename = "NO_EXIF")]
    NoExif,
    #[serde(rename = "SOFTWARE_TAG")]
    SoftwareTag,
    #[serde(rename = "MISSING_DATETIME_ORIGINAL")]
    MissingDateTimeOriginal,
    #[serde(rename = "DATETIME_MTIME_MISMATCH")]
    DateTimeMtimeMismatch,
    #[serde(rename = "MISSING_CAMERA_INFO")]
    MissingCameraInfo,
    #[serde(rename = "THUMBNAIL_MISMATCH")]
    ThumbnailMismatch,
}

impl fmt::Display for FlagCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            FlagCode::NoExif => "NO_EXIF",
            FlagCode::SoftwareTag => "SOFTWARE_TAG",
            FlagCode::MissingDateTimeOriginal => "MISSING_DATETIME_ORIGINAL",
            FlagCode::DateTimeMtimeMismatch => "DATETIME_MTIME_MISMATCH",
            FlagCode::MissingCameraInfo => "MISSING_CAMERA_INFO",
            FlagCode::ThumbnailMismatch => "THUMBNAIL_MISMATCH",
        };
        f.write_str(s)
    }
}

/// A single forensic finding with a human-readable explanation.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub code: FlagCode,
    /// Short headline.
    pub title: String,
    /// Why this matters, in plain language.
    pub explanation: String,
    /// Case-specific detail (tag values, dimensions, etc.).
    pub detail: String,
}

/// Largest UTC offset in use (UTC+14, Line Islands). DateTimeOriginal without
/// OffsetTimeOriginal can be up to this far ahead of UTC on a real original.
const MAX_UTC_OFFSET_SECS: i64 = 14 * 3600;

/// Run all flag-detection rules against normalized tag data.
///
/// Pure function of `TagData` — unit-testable without real image files.
pub fn detect_flags(t: &TagData) -> Vec<Finding> {
    let mut findings = Vec::new();

    if !t.has_exif {
        findings.push(Finding {
            code: FlagCode::NoExif,
            title: "No EXIF metadata found".into(),
            explanation: "This file contains no EXIF metadata at all. A photo taken \
                by a camera or phone almost always carries EXIF data, so its absence on \
                a claimed original is suspicious — the metadata may have been stripped \
                by editing software, a re-save, or deliberate removal. (Note: messaging \
                apps and social media also strip EXIF, so absence alone is not proof of \
                tampering.)"
                .into(),
            detail: "No EXIF segment present in file".into(),
        });
        // Everything below needs EXIF data; nothing more to check.
        return findings;
    }

    if let Some(sw) = t
        .software
        .as_ref()
        .filter(|sw| !is_camera_firmware(sw, t.make.as_deref(), t.model.as_deref()))
    {
        findings.push(Finding {
            code: FlagCode::SoftwareTag,
            title: "Editing software tag present".into(),
            explanation: "The Software tag records the last program that wrote the \
                file. A value here (e.g. Photoshop, GIMP) means the image was saved by \
                software after capture — the file has been edited or at least re-encoded, \
                and is not a bit-for-bit camera original. (Camera and phone firmware \
                versions, which cameras also write to this tag, are not flagged.)"
                .into(),
            detail: format!("Software tag: \"{sw}\""),
        });
    }

    match t.datetime_original_epoch() {
        None => findings.push(Finding {
            code: FlagCode::MissingDateTimeOriginal,
            title: "DateTimeOriginal missing or unparseable".into(),
            explanation: "Cameras stamp every shot with DateTimeOriginal — the moment \
                the shutter fired. Its absence (or a malformed value) on a claimed \
                original suggests the metadata was edited, stripped, or produced by \
                non-camera software."
                .into(),
            detail: match &t.datetime_original {
                Some(v) => format!("Unparseable DateTimeOriginal value: \"{v}\""),
                None => "DateTimeOriginal tag absent".into(),
            },
        }),
        Some(dto_local) => {
            if let Some(mtime) = t.file_mtime {
                // DateTimeOriginal is local camera time, mtime is UTC. With a
                // recorded offset we can convert exactly. Without one, the
                // capture instant could be anywhere from UTC-12 to UTC+14, so
                // only call it impossible if it's later than mtime under every
                // offset (i.e. more than 14 hours ahead).
                let (dto_utc, slack, tz_note) = match t.offset_original_secs() {
                    Some(off) => (
                        dto_local - off,
                        0,
                        format!(" (OffsetTimeOriginal {})", t.offset_time_original.as_deref().unwrap_or("")),
                    ),
                    None => (
                        dto_local,
                        MAX_UTC_OFFSET_SECS,
                        " (no OffsetTimeOriginal; allowed up to 14 hours for the camera's time zone)".to_string(),
                    ),
                };
                if dto_utc - slack > mtime {
                    findings.push(Finding {
                        code: FlagCode::DateTimeMtimeMismatch,
                        title: "DateTimeOriginal is later than the file's modification time".into(),
                        explanation: "The EXIF timestamp says the photo was taken AFTER \
                            the file on disk was last modified — which is impossible for \
                            an untouched original. Either the capture timestamp was forged, \
                            or the file's mtime was tampered with (e.g. via touch). (Note: \
                            the reverse — mtime later than capture — is normal, since files \
                            get copied and re-saved.)"
                            .into(),
                        detail: format!(
                            "DateTimeOriginal: {}{}, file mtime: {}",
                            t.datetime_original.as_deref().unwrap_or("?"),
                            tz_note,
                            format_epoch(mtime)
                        ),
                    });
                }
            }
        }
    }

    if t.make.is_none() || t.model.is_none() {
        let missing: Vec<&str> = [
            t.make.is_none().then_some("Make"),
            t.model.is_none().then_some("Model"),
        ]
        .into_iter()
        .flatten()
        .collect();
        findings.push(Finding {
            code: FlagCode::MissingCameraInfo,
            title: "Camera Make/Model missing".into(),
            explanation: "Every digital camera and phone records its Make and Model. \
                Missing camera identification on a claimed original means the metadata \
                was stripped or the file never passed through a camera."
                .into(),
            detail: format!("Missing: {}", missing.join(", ")),
        });
    }

    if t.thumbnail_present {
        if let (Some((tw, th)), Some((iw, ih))) = (t.thumbnail_dimensions, t.image_dimensions) {
            let ratio_thumb = tw as f64 / th as f64;
            let ratio_main = iw as f64 / ih as f64;
            let rel_diff = ((ratio_thumb - ratio_main) / ratio_main).abs();
            // Allow one pixel of rounding in the thumbnail's height: small
            // thumbnails can't hit the exact ratio (e.g. 64x40 for 100x64).
            let rounding_only = (th as f64 - tw as f64 / ratio_main).abs() <= 1.0;
            if rel_diff > 0.01 && !rounding_only && !is_dcf_letterbox((tw, th), (iw, ih)) {
                findings.push(Finding {
                    code: FlagCode::ThumbnailMismatch,
                    title: "Embedded thumbnail dimensions don't match the main image".into(),
                    explanation: "Cameras generate the embedded preview thumbnail at capture \
                        time, with the same aspect ratio as the photo. Many editors update \
                        the main image but leave the original thumbnail behind (or vice \
                        versa). A mismatch means the thumbnail and the visible image come \
                        from different moments in the file's history — a classic sign of \
                        editing."
                        .into(),
                    detail: format!(
                        "Thumbnail: {}x{} (ratio {:.3}), main image: {}x{} (ratio {:.3})",
                        tw, th, ratio_thumb, iw, ih, ratio_main
                    ),
                });
            }
        }
    }

    findings
}

/// The DCF camera standard uses a fixed 160x120 thumbnail. Cameras with a
/// wider sensor (3:2, 16:9) letterbox the picture inside it, so a 160x120
/// thumbnail on an image wider than 4:3 (same orientation) is normal, not a
/// sign of editing.
fn is_dcf_letterbox((tw, th): (u32, u32), (iw, ih): (u32, u32)) -> bool {
    let landscape = (tw, th) == (160, 120) && iw > ih && (iw as f64 / ih as f64) > 4.0 / 3.0;
    let portrait = (tw, th) == (120, 160) && ih > iw && (ih as f64 / iw as f64) > 4.0 / 3.0;
    landscape || portrait
}

/// Format epoch seconds as a readable UTC date-time (for detail strings).
fn format_epoch(epoch: i64) -> String {
    let days = epoch.div_euclid(86400);
    let secs = epoch.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Cameras and phones write their own firmware / OS version into the Software
/// tag (iPhone: "17.2.1", Canon: "Firmware Version 1.8.2", Sony: "ILCE-7M3
/// v3.00", Nikon: "Ver.1.10", Fujifilm: "Digital Camera X-T4 Ver1.20", Samsung:
/// "G991BXXS5DVL1"). That is the device that took the photo, not editing
/// software, so it must not raise `SOFTWARE_TAG`.
///
/// This is an allowlist on purpose: a value counts as firmware only if, after
/// dropping the camera's own Make/Model words and generic words like "Firmware",
/// "Version" or "Digital Camera", nothing is left but dotted version numbers. A
/// named program (Photoshop, GIMP, Snapseed...) always leaves a name behind, so
/// unknown or new editors are still flagged.
fn is_camera_firmware(software: &str, make: Option<&str>, model: Option<&str>) -> bool {
    let software = software.trim();
    if software.is_empty() {
        return false;
    }
    // Samsung-style build code, e.g. "G991BXXS5DVL1": one token of 8+ upper-case
    // letters and digits, mixing both.
    if software.len() >= 8
        && software
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && software.bytes().any(|b| b.is_ascii_digit())
        && software.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 3
    {
        return true;
    }

    let device_words: Vec<String> = make
        .into_iter()
        .chain(model)
        .flat_map(|s| s.split_whitespace())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    const GENERIC: [&str; 7] = [
        "firmware", "version", "ver", "ver.", "v", "digital", "camera",
    ];

    let mut saw_version = false;
    for token in software.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if is_version_token(&lower) {
            saw_version = true;
        } else if !GENERIC.contains(&lower.as_str()) && !device_words.contains(&lower) {
            return false;
        }
    }
    saw_version
}

/// "17.2.1", "v3.00", "ver1.20", "ver.1.10", "1.0.1a": a dotted number with an
/// optional "v"/"ver"/"ver." prefix and an optional trailing letter.
fn is_version_token(t: &str) -> bool {
    let t = t
        .strip_prefix("ver.")
        .or_else(|| t.strip_prefix("ver"))
        .or_else(|| t.strip_prefix('v'))
        .unwrap_or(t);
    let t = t
        .strip_suffix(|c: char| c.is_ascii_lowercase())
        .unwrap_or(t);
    let mut parts = t.split('.');
    let first_ok = parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let mut rest = 0;
    for p in parts {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        rest += 1;
    }
    first_ok && rest >= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_data() -> TagData {
        // A plausible, unflagged camera original.
        TagData {
            has_exif: true,
            software: None,
            datetime_original: Some("2024:03:10 14:22:01".into()),
            offset_time_original: None,
            file_mtime: Some(crate::tags::parse_exif_datetime("2024:03:11 09:00:00").unwrap()),
            make: Some("Canon".into()),
            model: Some("Canon EOS R5".into()),
            image_dimensions: Some((8192, 5464)),
            thumbnail_present: true,
            thumbnail_dimensions: Some((160, 107)),
        }
    }

    fn codes(findings: &[Finding]) -> Vec<FlagCode> {
        findings.iter().map(|f| f.code).collect()
    }

    #[test]
    fn clean_original_has_no_flags() {
        assert!(detect_flags(&clean_data()).is_empty());
    }

    #[test]
    fn missing_exif_is_flagged_and_short_circuits() {
        let mut t = clean_data();
        t.has_exif = false;
        t.software = Some("GIMP 2.10".into()); // would flag if EXIF were parsed
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::NoExif]);
        assert!(findings[0].explanation.contains("absence"));
    }

    #[test]
    fn software_tag_is_flagged_with_value() {
        let mut t = clean_data();
        t.software = Some("Adobe Photoshop 25.0 (Windows)".into());
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::SoftwareTag]);
        assert!(findings[0].detail.contains("Photoshop"));
    }

    fn with_software(software: &str, make: &str, model: &str) -> Vec<FlagCode> {
        let mut t = clean_data();
        t.software = Some(software.into());
        t.make = Some(make.into());
        t.model = Some(model.into());
        codes(&detect_flags(&t))
    }

    #[test]
    fn camera_and_phone_firmware_is_not_an_editing_flag() {
        for (sw, make, model) in [
            ("17.2.1", "Apple", "iPhone 15 Pro"),
            ("16.0", "Apple", "iPhone 13"),
            ("12.5.7", "Apple", "iPhone 6"),
            ("Firmware Version 1.8.2", "Canon", "Canon EOS R5"),
            ("ILCE-7M3 v3.00", "SONY", "ILCE-7M3"),
            ("Ver.1.10", "NIKON CORPORATION", "NIKON Z 6"),
            ("Digital Camera X-T4 Ver1.20", "FUJIFILM", "X-T4"),
            ("G991BXXS5DVL1", "samsung", "SM-G991B"),
        ] {
            assert!(
                with_software(sw, make, model).is_empty(),
                "{sw:?} from {make} {model} should not be flagged"
            );
        }
    }

    #[test]
    fn editing_software_is_still_flagged_even_with_a_version() {
        for sw in [
            "Adobe Photoshop 25.0 (Windows)",
            "Adobe Photoshop Lightroom Classic 13.0 (Macintosh)",
            "GIMP 2.10.38",
            "Snapseed 2.0",
            "Photos 7.0",
            "Some New Editor v1.2",
            "Editor",
            "Paint.NET 5.0.1",
        ] {
            assert_eq!(
                with_software(sw, "Apple", "iPhone 15 Pro"),
                vec![FlagCode::SoftwareTag],
                "{sw:?} should be flagged"
            );
        }
    }

    #[test]
    fn missing_datetime_original_is_flagged() {
        let mut t = clean_data();
        t.datetime_original = None;
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::MissingDateTimeOriginal]);
    }

    #[test]
    fn unparseable_datetime_original_is_flagged() {
        let mut t = clean_data();
        t.datetime_original = Some("not a date".into());
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::MissingDateTimeOriginal]);
        assert!(findings[0].detail.contains("not a date"));
    }

    #[test]
    fn datetime_after_mtime_is_impossible_and_flagged() {
        let mut t = clean_data();
        // Taken "2024-03-12" but file last written 2024-03-11.
        t.datetime_original = Some("2024:03:12 08:00:00".into());
        t.file_mtime = Some(crate::tags::parse_exif_datetime("2024:03:11 09:00:00").unwrap());
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::DateTimeMtimeMismatch]);
    }

    #[test]
    fn datetime_before_mtime_is_normal_and_not_flagged() {
        let mut t = clean_data();
        // Taken 2024-03-10, copied/re-saved 2024-06-01 — perfectly normal.
        t.file_mtime = Some(crate::tags::parse_exif_datetime("2024:06:01 12:00:00").unwrap());
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn local_time_ahead_of_utc_without_offset_is_not_flagged() {
        // Shot at 14:00 local in UTC+2 (12:00 UTC), copied at 12:30 UTC.
        let mut t = clean_data();
        t.datetime_original = Some("2024:03:10 14:00:00".into());
        t.file_mtime = Some(crate::tags::parse_exif_datetime("2024:03:10 12:30:00").unwrap());
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn offset_time_original_is_applied() {
        let mut t = clean_data();
        t.datetime_original = Some("2024:03:10 14:00:00".into());
        t.file_mtime = Some(crate::tags::parse_exif_datetime("2024:03:10 12:30:00").unwrap());
        // +02:00: capture was 12:00 UTC, before mtime. Clean.
        t.offset_time_original = Some("+02:00".into());
        assert!(detect_flags(&t).is_empty());
        // +00:00: capture was 14:00 UTC, after mtime. Impossible.
        t.offset_time_original = Some("+00:00".into());
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::DateTimeMtimeMismatch]);
        assert!(findings[0].detail.contains("+00:00"));
    }

    #[test]
    fn datetime_mtime_rule_has_an_inclusive_boundary() {
        for offset in [None, Some("+02:00")] {
            let mut t = clean_data();
            t.datetime_original = Some("2024:03:10 14:00:00".into());
            t.offset_time_original = offset.map(str::to_string);
            let capture = t.datetime_original_epoch().unwrap();
            let offset_secs = offset
                .and_then(crate::tags::parse_utc_offset)
                .unwrap_or_default();
            let slack = if offset.is_none() {
                MAX_UTC_OFFSET_SECS
            } else {
                0
            };
            let earliest_possible_capture = capture - offset_secs - slack;

            t.file_mtime = Some(earliest_possible_capture);
            assert!(detect_flags(&t).is_empty(), "offset: {offset:?}");

            t.file_mtime = Some(earliest_possible_capture - 1);
            assert_eq!(
                codes(&detect_flags(&t)),
                vec![FlagCode::DateTimeMtimeMismatch],
                "offset: {offset:?}"
            );
        }
    }

    #[test]
    fn dcf_letterboxed_thumbnail_on_3_2_image_is_not_flagged() {
        let mut t = clean_data();
        t.image_dimensions = Some((6000, 4000)); // 3:2 DSLR
        t.thumbnail_dimensions = Some((160, 120)); // DCF standard, letterboxed
        assert!(detect_flags(&t).is_empty());
        // But a 160x120 thumbnail on a square crop still is.
        t.image_dimensions = Some((4000, 4000));
        assert_eq!(codes(&detect_flags(&t)), vec![FlagCode::ThumbnailMismatch]);
    }

    #[test]
    fn one_pixel_thumbnail_rounding_is_not_flagged() {
        let mut t = clean_data();
        t.image_dimensions = Some((100, 64));
        t.thumbnail_dimensions = Some((64, 40)); // 64 / 1.5625 = 40.96
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn utc_offset_parsing() {
        assert_eq!(crate::tags::parse_utc_offset("+02:00"), Some(7200));
        assert_eq!(crate::tags::parse_utc_offset("-05:30"), Some(-19800));
        assert_eq!(crate::tags::parse_utc_offset("+14:00"), Some(50400));
        assert_eq!(crate::tags::parse_utc_offset("02:00"), None);
        assert_eq!(crate::tags::parse_utc_offset("+15:00"), None);
        assert_eq!(crate::tags::parse_utc_offset("   :  "), None);
    }

    #[test]
    fn missing_make_and_model_are_flagged() {
        let mut t = clean_data();
        t.make = None;
        t.model = None;
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::MissingCameraInfo]);
        assert_eq!(findings[0].detail, "Missing: Make, Model");
    }

    #[test]
    fn missing_model_only_names_model() {
        let mut t = clean_data();
        t.model = None;
        let findings = detect_flags(&t);
        assert_eq!(findings[0].detail, "Missing: Model");
    }

    #[test]
    fn thumbnail_aspect_mismatch_is_flagged() {
        let mut t = clean_data();
        t.thumbnail_dimensions = Some((160, 160)); // square thumb vs 3:2 image
        let findings = detect_flags(&t);
        assert_eq!(codes(&findings), vec![FlagCode::ThumbnailMismatch]);
    }

    #[test]
    fn thumbnail_with_matching_ratio_is_fine() {
        let mut t = clean_data();
        t.thumbnail_dimensions = Some((320, 213)); // 3:2-ish, within tolerance
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn thumbnail_mismatch_needs_known_dimensions() {
        let mut t = clean_data();
        t.thumbnail_dimensions = None; // present but dims unknown → cannot compare
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn no_thumbnail_no_flag() {
        let mut t = clean_data();
        t.thumbnail_present = false;
        assert!(detect_flags(&t).is_empty());
    }

    #[test]
    fn multiple_flags_stack_in_order() {
        let t = TagData {
            has_exif: true,
            software: Some("GIMP 2.10.38".into()),
            datetime_original: None,
            offset_time_original: None,
            file_mtime: Some(1_700_000_000),
            make: None,
            model: Some("Pixel".into()),
            image_dimensions: Some((4000, 3000)),
            thumbnail_present: true,
            thumbnail_dimensions: Some((100, 100)),
        };
        let findings = detect_flags(&t);
        assert_eq!(
            codes(&findings),
            vec![
                FlagCode::SoftwareTag,
                FlagCode::MissingDateTimeOriginal,
                FlagCode::MissingCameraInfo,
                FlagCode::ThumbnailMismatch,
            ]
        );
        // Every finding must carry a human explanation.
        for f in &findings {
            assert!(!f.explanation.is_empty());
            assert!(!f.detail.is_empty());
        }
    }

    #[test]
    fn exif_datetime_parsing() {
        assert_eq!(
            crate::tags::parse_exif_datetime("1970:01:01 00:00:00"),
            Some(0)
        );
        assert_eq!(
            crate::tags::parse_exif_datetime("2024:03:10 14:22:01"),
            Some(1710080521)
        );
        assert_eq!(crate::tags::parse_exif_datetime("garbage"), None);
        assert_eq!(
            crate::tags::parse_exif_datetime("2024:13:01 00:00:00"),
            None
        );
    }
}
