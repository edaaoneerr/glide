//! Choosing updates from the GitHub Releases list (both platforms).
//!
//! * stable channel: newest non-prerelease newer than the running version
//! * beta channel:   newest release of any kind newer than the running version
//! * any listed version can also be installed on purpose (going back).

pub const REPO: &str = "edaaoneerr/glide";
pub const LIST_URL: &str = "https://api.github.com/repos/edaaoneerr/glide/releases?per_page=40";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub prerelease: bool,
    /// Download URL of this platform's asset.
    pub url: String,
}

/// This platform's release asset: the first name a release carries wins.
/// Releases from before the rename only have the old monkvm names, so they
/// stay installable ("install another version").
pub const WIN_ASSETS: &[&str] = &["glide.exe", "monkvm.exe"];
pub const MAC_ASSETS: &[&str] = &["glide-mac.zip", "monkvm-mac.zip"];

/// Parse the GitHub releases list, keeping releases that carry one of
/// `assets` (WIN_ASSETS or MAC_ASSETS), newest version first.
pub fn parse(json: &[u8], assets: &[&str]) -> Result<Vec<Release>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let mut out: Vec<Release> = v
        .as_array()
        .ok_or("unexpected releases answer")?
        .iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter_map(|r| {
            let version = r["tag_name"].as_str()?.trim_start_matches('v').to_string();
            let list = r["assets"].as_array()?;
            let url = assets.iter().find_map(|n| list.iter().find(|a| a["name"] == *n))?["browser_download_url"].as_str()?.to_string();
            Some(Release { version, prerelease: r["prerelease"].as_bool().unwrap_or(false), url })
        })
        .collect();
    out.sort_by(|a, b| {
        if crate::version_newer(&a.version, &b.version) {
            std::cmp::Ordering::Less
        } else if crate::version_newer(&b.version, &a.version) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    Ok(out)
}

/// The update to offer, if any.
pub fn pick<'a>(list: &'a [Release], current: &str, beta: bool) -> Option<&'a Release> {
    list.iter().find(|r| (beta || !r.prerelease) && crate::version_newer(&r.version, current))
}

pub fn find<'a>(list: &'a [Release], version: &str) -> Option<&'a Release> {
    let v = version.trim_start_matches('v');
    list.iter().find(|r| r.version == v)
}

/// Versions to offer in "install another version" (newest first).
pub fn menu(list: &[Release], max: usize) -> serde_json::Value {
    serde_json::Value::Array(
        list.iter().take(max).map(|r| serde_json::json!({ "v": r.version, "pre": r.prerelease })).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const J: &str = r#"[
      {"tag_name":"v0.1.30","prerelease":true,"draft":false,"assets":[{"name":"monkvm.exe","browser_download_url":"https://x/old30.exe"},{"name":"glide.exe","browser_download_url":"https://x/30.exe"},{"name":"glide-mac.zip","browser_download_url":"https://x/30.zip"}]},
      {"tag_name":"v0.1.25","prerelease":false,"draft":false,"assets":[{"name":"monkvm.exe","browser_download_url":"https://x/25.exe"},{"name":"monkvm-mac.zip","browser_download_url":"https://x/25.zip"}]},
      {"tag_name":"v0.1.9","prerelease":false,"draft":false,"assets":[{"name":"glide.exe","browser_download_url":"https://x/9.exe"}]},
      {"tag_name":"v0.1.31","prerelease":false,"draft":true,"assets":[{"name":"glide.exe","browser_download_url":"https://x/31.exe"}]}
    ]"#;

    #[test]
    fn channels_and_rollback() {
        let l = parse(J.as_bytes(), WIN_ASSETS).unwrap();
        assert_eq!(l.iter().map(|r| r.version.as_str()).collect::<Vec<_>>(), vec!["0.1.30", "0.1.25", "0.1.9"]);
        assert_eq!(pick(&l, "0.1.25", false), None);
        assert_eq!(pick(&l, "0.1.25", true).unwrap().url, "https://x/30.exe");
        assert_eq!(pick(&l, "0.1.20", false).unwrap().version, "0.1.25");
        assert_eq!(find(&l, "v0.1.25").unwrap().url, "https://x/25.exe");
        let m = parse(J.as_bytes(), MAC_ASSETS).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(menu(&l, 2).as_array().unwrap().len(), 2);
    }
}

/// Keep a copy of config.toml before switching versions, so going back to
/// an older build never loses the setup: `<dir>/backups/config-<from>-to-<to>.toml`.
pub fn backup_config(dir: &std::path::Path, from: &str, to: &str) {
    let src = dir.join("config.toml");
    if !src.exists() {
        return;
    }
    let b = dir.join("backups");
    let _ = std::fs::create_dir_all(&b);
    let _ = std::fs::copy(&src, b.join(format!("config-{from}-to-{to}.toml")));
}
