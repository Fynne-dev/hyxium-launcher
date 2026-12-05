use std::path::Path;

use directories::BaseDirs;

/// Replaces the current user's home directory prefix with `~` for safe logging and diagnostics.
pub fn redact_home_path(path: &Path) -> String {
    let raw = path.display().to_string();
    redact_home_in_str(&raw)
}

/// Replaces occurrences of the user's home directory path in an arbitrary string with `~`.
pub fn redact_home_in_str(text: &str) -> String {
    let Some(base_dirs) = BaseDirs::new() else {
        return text.to_owned();
    };
    let home = base_dirs.home_dir().display().to_string();
    redact_prefix_in_str(text, &home)
}

fn redact_prefix_in_str(text: &str, home: &str) -> String {
    if home.is_empty() {
        return text.to_owned();
    }

    let trimmed = home.trim_end_matches(['\\', '/']);
    let slash_variant = trimmed.replace('\\', "/");
    let backslash_variant = trimmed.replace('/', "\\");

    let mut result = replace_case_aware(text, trimmed, "~");
    if slash_variant != trimmed {
        result = replace_case_aware(&result, &slash_variant, "~");
    }
    if backslash_variant != trimmed && backslash_variant != slash_variant {
        result = replace_case_aware(&result, &backslash_variant, "~");
    }
    result
}

#[cfg(windows)]
fn replace_case_aware(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_owned();
    }
    let lower_haystack = haystack.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut start = 0;

    while let Some(pos) = lower_haystack[start..].find(&lower_needle) {
        let abs = start + pos;
        out.push_str(&haystack[start..abs]);
        out.push_str(replacement);
        start = abs + needle.len();
    }
    out.push_str(&haystack[start..]);
    out
}

#[cfg(not(windows))]
fn replace_case_aware(haystack: &str, needle: &str, replacement: &str) -> String {
    haystack.replace(needle, replacement)
}

#[cfg(test)]
mod tests {
    use super::redact_prefix_in_str;

    #[test]
    fn redacts_both_slash_styles() {
        let home = r"C:\Users\example";
        assert_eq!(
            redact_prefix_in_str(r"Failed at C:\Users\example\AppData\Roaming\Hytale", home),
            r"Failed at ~\AppData\Roaming\Hytale"
        );
        assert_eq!(
            redact_prefix_in_str("Path: C:/Users/example/AppData/Roaming/Hytale", home),
            "Path: ~/AppData/Roaming/Hytale"
        );
    }
}
