//! Recognize persisted libneopkg error strings without changing stored data.
pub fn error_id(detail: &str) -> Option<u32> {
    match detail {
        "package too small" => Some(1077),
        "bad magic" => Some(1078),
        "bad header CRC" => Some(1079),
        "field out of bounds" => Some(1080),
        "bad file entry table" => Some(1081),
        "bad string pool" => Some(1082),
        "unsafe file path" => Some(1083),
        "duplicate file path" => Some(1084),
        "case-insensitive duplicate path" => Some(1085),
        "too many entries" => Some(1086),
        "malformed manifest" => Some(1087),
        "invalid payload format" => Some(1088),
        "duplicate singleton manifest tag" => Some(1089),
        "invalid package kind" => Some(1090),
        "invalid version" => Some(1091),
        "CRC mismatch" => Some(1092),
        "output buffer too small" => Some(1093),
        "unsupported format version" => Some(1094),
        "compressed packages are not supported" => Some(1095),
        "bad container footer" => Some(1096),
        "malformed signature block" => Some(1097),
        "missing SHA-256 file hash" => Some(1098),
        "file SHA-256 mismatch" => Some(1099),
        "payload SHA-256 mismatch" => Some(1100),
        "required manifest field missing" => Some(1101),
        "package exceeds size limits" => Some(1102),
        "package is not signed" => Some(1103),
        "signing key is not trusted" => Some(1104),
        "signing key is revoked" => Some(1105),
        "Ed25519 signature is invalid" => Some(1106),
        "missing release counter" => Some(1107),
        "release counter prevents rollback" => Some(1108),
        "package not found" => Some(1109),
        "no version satisfies the request" => Some(1110),
        "dependency cannot be resolved" => Some(1111),
        "package conflict" => Some(1112),
        "conflicting candidates for the same package" => Some(1113),
        "repository not found" => Some(1114),
        "repository index invalid" => Some(1115),
        "package not present in repository index" => Some(1116),
        "package is already installed" => Some(1117),
        "package is not installed" => Some(1118),
        "administrator privileges required" => Some(1119),
        "I/O error" => Some(1120),
        "read-only resource" => Some(1121),
        "transaction failed" => Some(1122),
        "an interrupted transaction needs recovery" => Some(1123),
        "invalid package state" => Some(1124),
        "package is incompatible with this system" => Some(1125),
        "unsupported operation" => Some(1126),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::error_id;
    #[test]
    fn recognizes_errors_and_preserves_unrecognized_details() {
        assert_eq!(error_id("package too small"), Some(1077));
        assert_eq!(error_id("unsupported operation"), Some(1126));
        assert_eq!(error_id("package too small extra"), None);
        assert_eq!(error_id("base boot slot A selected"), None);
        assert_eq!(error_id(""), None);
    }
}
