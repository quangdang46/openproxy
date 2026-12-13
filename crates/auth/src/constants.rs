//! OAuth client metadata and AWS-region validation
//! (`getOAuthClientMetadata`, `assertValidAwsRegion` —
//! `src/lib/oauth/constants/oauth.js`).
// ponytail: host platform enum via std::env::consts, like Node os.platform()/arch().

/// The `platform` field of [`OAuthClientMetadata`] — the JS
/// `getOAuthPlatformEnum()` result (`os.platform()` × `os.arch()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum OAuthPlatform {
    /// `platform()`/`arch()` pair the JS `default` arm maps to 0.
    Unknown = 0,
    /// macOS on Intel (`darwin` + non-arm64 `arch()`).
    MacX64 = 1,
    /// macOS on Apple Silicon (`darwin` + `arch() === "arm64"`).
    MacArm64 = 2,
    /// Linux on x64/other (`linux` + non-arm64 `arch()`).
    Linux = 3,
    /// Linux on ARM64 (`linux` + `arch() === "arm64"`).
    LinuxArm64 = 4,
    /// Windows (`win32`; Rust reports `"windows"`).
    Windows = 5,
}

impl OAuthPlatform {
    /// The numeric enum value the JS metadata object carries.
    pub fn code(self) -> i64 {
        self as i64
    }

    fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            0 => Self::Unknown,
            1 => Self::MacX64,
            2 => Self::MacArm64,
            3 => Self::Linux,
            4 => Self::LinuxArm64,
            5 => Self::Windows,
            _ => return None,
        })
    }
}

/// `{ ideType, platform, pluginType }` — the object
/// `getOAuthClientMetadata()` returns in JS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OAuthClientMetadata {
    /// Always 9 in the JS original (`ideType: 9`).
    pub ide_type: i64,
    /// `getOAuthPlatformEnum()` for the host this binary runs on.
    pub platform: OAuthPlatform,
    /// Always 2 in the JS original (`pluginType: 2`).
    pub plugin_type: i64,
}

fn platform_enum() -> i64 {
    let is_arm64 = std::env::consts::ARCH == "aarch64";
    match std::env::consts::OS {
        "macos" => {
            if is_arm64 {
                2
            } else {
                1
            }
        }
        "linux" => {
            if is_arm64 {
                4
            } else {
                3
            }
        }
        "windows" => 5,
        _ => 0,
    }
}

fn is_aws_region(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 5 || !b[0].is_ascii_lowercase() || !b[1].is_ascii_lowercase() || b[2] != b'-' {
        return false;
    }
    let mut i = 3;
    let start = i;
    while i < b.len() && b[i].is_ascii_lowercase() {
        i += 1;
    }
    if i == start || i >= b.len() || b[i] != b'-' {
        return false;
    }
    i += 1;
    let digits = b.len() - i;
    (1..=2).contains(&digits) && b[i..].iter().all(u8::is_ascii_digit)
}

/// `getOAuthClientMetadata()` -> `{ ideType: 9, platform, pluginType: 2 }`.
pub fn oauth_client_metadata() -> Result<OAuthClientMetadata, String> {
    let code = platform_enum();
    let platform = OAuthPlatform::from_code(code)
        .ok_or_else(|| format!("oauth_client_metadata: unknown platform code {code}"))?;
    Ok(OAuthClientMetadata {
        ide_type: 9,
        platform,
        plugin_type: 2,
    })
}

/// `assertValidAwsRegion(region)` — `/^[a-z]{2}-[a-z]+-\d{1,2}$/`.
pub fn assert_valid_aws_region(region: &str) -> Result<&str, String> {
    if is_aws_region(region) {
        Ok(region)
    } else {
        Err("Invalid region".to_string())
    }
}
