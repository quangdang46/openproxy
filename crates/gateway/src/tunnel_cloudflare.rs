//! Pure helpers ported from
//! `src/lib/tunnel/cloudflare/cloudflared.js`
//! (`PLATFORM_MAPPINGS`, `PLATFORM_FALLBACK`, `getDownloadUrl`,
//! `QUICK_TUNNEL_PROTOCOLS`); download/spawn IO stays JS.

/// `GITHUB_BASE_URL` (`cloudflared.js:16`).
pub const GITHUB_BASE_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/latest/download";

/// `PLATFORM_MAPPINGS` (`cloudflared.js:18`).
pub fn platform_binary(platform: &str, arch: &str) -> Option<&'static str> {
    Some(match (platform, arch) {
        ("darwin", "x64") => "cloudflared-darwin-amd64.tgz",
        ("darwin", "arm64") => "cloudflared-darwin-arm64.tgz",
        ("win32", "x64") => "cloudflared-windows-amd64.exe",
        ("win32", "ia32") | ("win32", "arm64") => "cloudflared-windows-386.exe",
        ("linux", "x64") => "cloudflared-linux-amd64",
        ("linux", "arm64") => "cloudflared-linux-arm64",
        _ => return None,
    })
}

/// `PLATFORM_FALLBACK` (`cloudflared.js:32`).
pub fn platform_fallback(platform: &str) -> Option<&'static str> {
    Some(match platform {
        "darwin" => "cloudflared-darwin-amd64.tgz",
        "win32" => "cloudflared-windows-386.exe",
        "linux" => "cloudflared-linux-amd64",
        _ => return None,
    })
}

/// `getDownloadUrl(platform, arch)` (`cloudflared.js:43`):
/// mapped binary or platform fallback; unsupported platform is an
/// error (`Unsupported platform: {platform}`).
pub fn get_download_url(platform: &str, arch: &str) -> Result<String, String> {
    let fallback =
        platform_fallback(platform).ok_or_else(|| format!("Unsupported platform: {platform}"))?;
    let binary = platform_binary(platform, arch).unwrap_or(fallback);
    Ok(format!("{GITHUB_BASE_URL}/{binary}"))
}

/// `QUICK_TUNNEL_PROTOCOLS = {"http2", "quic", "auto"}`
/// (`cloudflared.js:15`) — membership check.
pub fn is_quick_tunnel_protocol(protocol: &str) -> bool {
    matches!(protocol, "http2" | "quic" | "auto")
}
