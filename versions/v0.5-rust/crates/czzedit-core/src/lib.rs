pub mod db;
pub mod error;
pub mod text;

pub use db::{hidden_sessions, open_db, open_editor_db, open_general_db, SCHEMA_VERSION};
pub use error::{AppError, Result};
pub use text::{
    clean_phrase, csv_field, csv_safe, format_hms, format_stamp_ms, format_timecode,
    fps_nominal, is_uuid32_lower, normalized, parse_timecode_ms, sha256_hex, strip_control_chars,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_safe_and_emote_collapse() {
        assert_eq!(csv_safe("\u{202e}hello"), "hello");
        assert_eq!(csv_safe("\t=1+1"), "'\t=1+1");
        assert_eq!(csv_safe("\rfoo"), "'\rfoo");
        assert_eq!(csv_safe("  =SUM(A1)"), "'  =SUM(A1)");
        assert_eq!(csv_safe("normal"), "normal");
        assert_eq!(clean_phrase("{:ziyuuhue:}{:ziyuuhue:}", 20), ":ziyuuhue:×2");
    }

    #[test]
    fn timecode_formatting_and_parsing() {
        assert_eq!(parse_timecode_ms("01:02:03.004").unwrap(), 3_723_004);
        assert_eq!(format_hms(3_723_004), "01:02:03");
        assert_eq!(format_timecode(1000, 60.0).unwrap(), "00:00:01:00");
        assert_eq!(format_timecode(1500, 60.0).unwrap(), "00:00:01:30");
        assert_eq!(format_timecode(1000, 24.0).unwrap(), "00:00:01:00");
        assert!(format_timecode(1000, 120.0).is_err());
    }
}
