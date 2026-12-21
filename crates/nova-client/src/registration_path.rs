//! Normalize executable paths stored in the user's MCP configuration.
use std::borrow::Cow;

/// Convert Windows verbatim disk and UNC paths to their ordinary spelling.
pub fn normal_executable_path(path: &str) -> Cow<'_, str> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return Cow::Owned(format!(r"\\{unc}"));
    }
    Cow::Borrowed(path.strip_prefix(r"\\?\").unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_verbatim_prefix_and_preserves_normal_paths() {
        for (input, expected) in [
            (r"\\?\C:\Users\test\nova-client.exe", r"C:\Users\test\nova-client.exe"),
            (r"\\?\UNC\server\share\nova-client.exe", r"\\server\share\nova-client.exe"),
            (r"C:\Users\test\nova-client.exe", r"C:\Users\test\nova-client.exe"),
            ("/usr/bin/nova-client", "/usr/bin/nova-client"),
        ] {
            assert_eq!(normal_executable_path(input), expected);
        }
    }
}
