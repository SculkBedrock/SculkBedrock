//! 版本包缺失时从 GitHub 仓库拉取。
//!
//! Fetches version packs from the GitHub repository when none is installed.
//!
//! 仓库：<https://github.com/SculkBedrock/VersionPacks>
//!
//! 设计约束：
//! - **只读网络**：只发 GET，不写远端；
//! - **不覆盖本地**：目标目录已存在且非空时拒绝下载（绝不破坏用户已有的包）；
//! - **路径穿越防护**：解包只接受 `<zip 根>/<包名>/…` 下的条目，且拒绝 `..`；
//! - **失败即报错**：网络/解析/解包失败都返回 `Err`，由调用方决定是否继续等待用户手动放置。
//!
//! Design constraints: read-only network, never overwrite an existing pack,
//! reject path traversal while extracting, and fail loudly.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 仓库内容列表 API。
///
/// Repository contents API.
const REPO_CONTENTS_API: &str = "https://api.github.com/repos/SculkBedrock/VersionPacks/contents/";

/// 仓库 main 分支的 zipball（直连 codeload；镜像代理统一走 GitHub archive URL）。
///
/// The repository's main-branch zipball (direct codeload; mirrors use the
/// standard GitHub archive URL).
const REPO_ZIPBALL: &str =
    "https://codeload.github.com/SculkBedrock/VersionPacks/zip/refs/heads/main";

/// 供国内 GitHub 文件代理拼接的标准归档 URL。
///
/// Standard GitHub archive URL rewritten behind domestic mirror prefixes.
const REPO_ARCHIVE_ZIP: &str =
    "https://github.com/SculkBedrock/VersionPacks/archive/refs/heads/main.zip";

/// zipball 解压后的顶层目录名。
///
/// Top-level directory name inside the zipball.
const ZIPBALL_ROOT: &str = "VersionPacks-main";

/// GitHub 下载加速代理预设。
///
/// Preset GitHub download mirror/proxy option shown in the welcome UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitHubMirrorPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub prefix: &'static str,
}

/// 内置可选国内 GitHub 下载代理列表（第 0 项为直连）。
///
/// Built-in GitHub download mirror presets (index 0 = direct GitHub).
pub const DEFAULT_GITHUB_MIRRORS: &[GitHubMirrorPreset] = &[
    GitHubMirrorPreset {
        id: "direct",
        label: "直连 GitHub / Direct",
        prefix: "",
    },
    GitHubMirrorPreset {
        id: "gh-proxy.org",
        label: "国内代理: gh-proxy.org",
        prefix: "https://gh-proxy.org/",
    },
    GitHubMirrorPreset {
        id: "ghfast.top",
        label: "国内代理: ghfast.top",
        prefix: "https://ghfast.top/",
    },
    GitHubMirrorPreset {
        id: "ghproxy.net",
        label: "国内代理: ghproxy.net",
        prefix: "https://ghproxy.net/",
    },
    GitHubMirrorPreset {
        id: "hk.gh-proxy.org",
        label: "国内代理: hk.gh-proxy.org",
        prefix: "https://hk.gh-proxy.org/",
    },
];

/// 规整化镜像前缀：仅接受非空 `http://` 或 `https://` 前缀，并确保结尾带单个 `/`。
///
/// Normalizes a user/env/preset mirror prefix to `<scheme>://<host>.../`.
pub fn normalize_mirror_prefix(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let mut normalized = trimmed.trim_end_matches('/').to_string();
    normalized.push('/');
    Some(normalized)
}

/// 从环境变量 `SC_GITHUB_PROXY` 读取自定义 GitHub 镜像前缀（若合法）。
///
/// Reads an optional custom mirror prefix from `SC_GITHUB_PROXY`.
pub fn env_github_mirror() -> Option<String> {
    let raw = std::env::var("SC_GITHUB_PROXY").ok()?;
    normalize_mirror_prefix(&raw)
}

/// 按可选镜像前缀构造仓库 zipball 下载 URL。
///
/// Builds the repository zipball URL for direct access or a domestic mirror.
pub fn build_zipball_url(mirror_prefix: Option<&str>) -> String {
    if let Some(prefix) = mirror_prefix.and_then(normalize_mirror_prefix) {
        format!("{prefix}{REPO_ARCHIVE_ZIP}")
    } else {
        REPO_ZIPBALL.to_string()
    }
}

/// Bounded response size for the GitHub contents JSON listing (4 MiB).
const MAX_API_JSON_BYTES: u64 = 4 * 1024 * 1024;

/// Bounded response size for the repository zipball archive (256 MiB).
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

/// 单个远端版本包的描述。
///
/// Description of one remote version pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePack {
    /// 包目录名（同时也是本地目录名）。
    ///
    /// Pack directory name (also the local directory name).
    pub name: String,
}

/// 列出远端仓库里的版本包目录（忽略文件与隐藏目录）。
///
/// Lists the version-pack directories in the remote repository (files and
/// dot-directories are ignored).
///
/// - `timeout`: 单次请求的总超时
pub fn list_remote_packs(timeout: Duration) -> Result<Vec<RemotePack>, String> {
    let bytes = http_get_bytes(
        REPO_CONTENTS_API,
        "application/vnd.github+json",
        timeout,
        MAX_API_JSON_BYTES,
    )?;
    let body = String::from_utf8(bytes).map_err(|e| format!("响应不是 UTF-8: {e}"))?;
    parse_remote_packs_json(&body)
}

/// Parse GitHub contents API JSON into sorted [`RemotePack`] entries.
pub fn parse_remote_packs_json(body: &str) -> Result<Vec<RemotePack>, String> {
    let entries: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("版本包列表不是合法 JSON: {e}"))?;
    let array = entries
        .as_array()
        .ok_or_else(|| "版本包列表不是数组".to_string())?;
    let mut packs = Vec::new();
    for entry in array {
        let Some(kind) = entry.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if kind != "dir" {
            continue;
        }
        let Some(name) = entry.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        packs.push(RemotePack {
            name: name.to_string(),
        });
    }
    packs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packs)
}

/// Fetch the repository main-branch zipball bytes (bounded by [`MAX_ARCHIVE_BYTES`]).
/// Uses `SC_GITHUB_PROXY` when set, otherwise connects directly.
pub fn fetch_repo_zipball(timeout: Duration) -> Result<Vec<u8>, String> {
    let env_mirror = env_github_mirror();
    fetch_repo_zipball_with_mirror(timeout, env_mirror.as_deref())
}

/// Fetch the repository main-branch zipball bytes through an optional GitHub mirror prefix.
pub fn fetch_repo_zipball_with_mirror(
    timeout: Duration,
    mirror_prefix: Option<&str>,
) -> Result<Vec<u8>, String> {
    let url = build_zipball_url(mirror_prefix);
    http_get_bytes(
        &url,
        "application/octet-stream, */*",
        timeout,
        MAX_ARCHIVE_BYTES,
    )
}

/// Discover pack directories inside a repository zipball by locating
/// `<ZIPBALL_ROOT>/<name>/manifest.json`.
pub fn list_packs_from_zipball(bytes: &[u8]) -> Result<Vec<RemotePack>, String> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("zip 解析失败: {e}"))?;
    let root_prefix = format!("{ZIPBALL_ROOT}/");
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| format!("zip 条目读取失败: {e}"))?;
        let Some(rest) = entry.name().strip_prefix(&root_prefix) else {
            continue;
        };
        let Some((pack_name, file_rel)) = rest.split_once('/') else {
            continue;
        };
        if pack_name.is_empty() || pack_name.starts_with('.') || pack_name.contains("..") {
            continue;
        }
        if file_rel == "manifest.json" && !entry.is_dir() {
            names.insert(pack_name.to_string());
        }
    }
    Ok(names
        .into_iter()
        .map(|name| RemotePack { name })
        .collect())
}

/// 下载并解出指定版本包到 `dest_root/<name>`。
///
/// Downloads and extracts the given pack into `dest_root/<name>`.
///
/// - `name`: 远端包目录名（来自 [`list_remote_packs`]）
/// - `dest_root`: 本地版本包根目录（通常是 `version_packs/`）
/// - `timeout`: 下载总超时
///
/// 目标目录已存在时拒绝执行：宁可失败也不覆盖用户已有的包。
/// Refuses when the destination already exists: failing is better than
/// overwriting the user's pack.
pub fn download_pack(
    name: &str,
    dest_root: &Path,
    timeout: Duration,
) -> Result<PathBuf, String> {
    let env_mirror = env_github_mirror();
    download_pack_with_mirror(name, dest_root, timeout, env_mirror.as_deref())
}

/// 下载并解出指定版本包到 `dest_root/<name>`（可指定 GitHub 镜像前缀）。
pub fn download_pack_with_mirror(
    name: &str,
    dest_root: &Path,
    timeout: Duration,
    mirror_prefix: Option<&str>,
) -> Result<PathBuf, String> {
    ensure_pack_absent(name, dest_root)?;
    let bytes = fetch_repo_zipball_with_mirror(timeout, mirror_prefix)?;
    extract_pack_atomic(&bytes, name, dest_root)
}

fn ensure_pack_absent(name: &str, dest_root: &Path) -> Result<(), String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(format!("非法版本包名: {name:?}"));
    }
    let dest = dest_root.join(name);
    // 已存在**可用**包时绝不覆盖；只剩空壳/半成品目录（没有 manifest.json）
    // 则允许继续解包——否则上一轮下载中断会把启动永久卡死。
    //
    // Never overwrite a usable pack; a leftover shell without `manifest.json`
    // is allowed so an interrupted download cannot wedge startup forever.
    if dest.join("manifest.json").is_file() {
        return Err(format!(
            "目标位置已有可用版本包，拒绝覆盖: {}",
            dest.display()
        ));
    }
    Ok(())
}

/// Atomically extract one pack directory into `dest_root/<name>` via a staging
/// `.tmp-<name>` directory so an interrupted extraction never leaves a broken pack.
pub fn extract_pack_atomic(bytes: &[u8], name: &str, dest_root: &Path) -> Result<PathBuf, String> {
    ensure_pack_absent(name, dest_root)?;
    std::fs::create_dir_all(dest_root)
        .map_err(|e| format!("创建目录失败 {}: {e}", dest_root.display()))?;
    let dest = dest_root.join(name);
    let staging = dest_root.join(format!(".tmp-{name}"));
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    if let Err(err) = extract_pack_into(bytes, name, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    if dest.exists() {
        std::fs::remove_dir_all(&dest)
            .map_err(|e| format!("清理残留半成品目录失败 {}: {e}", dest.display()))?;
    }
    std::fs::rename(&staging, &dest)
        .map_err(|e| format!("落盘版本包失败 {}: {e}", dest.display()))?;
    Ok(dest)
}

/// 从 zipball 字节里解出单个包目录（网络无关，便于单测）。
///
/// Extracts one pack directory from zipball bytes (network-free, unit-testable).
///
/// 只接受 `<ZIPBALL_ROOT>/<name>/…` 下的条目，并把前缀剥掉后落到
/// `dest_root/<name>/…`；含 `..` 的条目直接跳过（路径穿越防护）。
///
/// Accepts only entries under `<ZIPBALL_ROOT>/<name>/…`, strips that prefix and
/// writes them to `dest_root/<name>/…`; entries containing `..` are skipped.
pub fn extract_pack(bytes: &[u8], name: &str, dest_root: &Path) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(format!("非法版本包名: {name:?}"));
    }
    let dest = dest_root.join(name);
    extract_pack_into(bytes, name, &dest)?;
    Ok(dest)
}

fn extract_pack_into(bytes: &[u8], name: &str, dest: &Path) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("zip 解析失败: {e}"))?;
    let prefix = format!("{ZIPBALL_ROOT}/{name}/");
    let mut written = 0usize;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("zip 条目读取失败: {e}"))?;
        let Some(relative) = entry.name().strip_prefix(&prefix) else {
            continue;
        };
        if relative.is_empty() {
            continue;
        }
        // 路径穿越防护：绝对路径、`..` 段一律跳过。
        if relative.starts_with('/')
            || relative
                .split('/')
                .any(|segment| segment == ".." || segment.is_empty())
        {
            continue;
        }
        let out_path = dest.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("创建目录失败 {}: {e}", out_path.display()))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录失败 {}: {e}", parent.display()))?;
        }
        let mut buffer = Vec::with_capacity((entry.size() as usize).min(32 * 1024 * 1024));
        entry
            .read_to_end(&mut buffer)
            .map_err(|e| format!("读取条目失败 {}: {e}", entry.name()))?;
        std::fs::write(&out_path, &buffer)
            .map_err(|e| format!("写入失败 {}: {e}", out_path.display()))?;
        written += 1;
    }

    if written == 0 {
        return Err(format!(
            "压缩包里没有找到版本包目录 {prefix}（仓库结构可能已变化）"
        ));
    }
    Ok(())
}

/// 本地是否已有可用的版本包（任一非隐藏子目录含 `manifest.json`，或存在 `.zip`/`.scver` 包）。
///
/// Whether a usable local version pack exists (any non-dot subdirectory with
/// `manifest.json`, or any non-dot `.zip`/`.scver` pack file).
///
/// - `root`: 版本包根目录
pub fn has_local_pack(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            return false;
        }
        if path.is_dir() {
            return path.join("manifest.json").is_file();
        }
        if path.is_file() {
            return path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("scver")
                });
        }
        false
    })
}

/// Select an HTTP/HTTPS proxy URL from env-style `(key, value)` pairs,
/// avoiding `ureq`'s default `ALL_PROXY`-first order where a `socks5://`
/// `ALL_PROXY` shadows a usable `HTTPS_PROXY` (because `ureq` is compiled
/// without `socks-proxy`).
fn select_http_proxy_from_pairs(pairs: &[(&str, &str)]) -> (Option<String>, bool) {
    const KEYS: &[&str] = &[
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];
    let mut saw_socks = false;
    for want in KEYS {
        for (k, v) in pairs {
            if k != want {
                continue;
            }
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            let lower = val.to_ascii_lowercase();
            if lower.starts_with("socks") {
                saw_socks = true;
                continue;
            }
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || !val.contains("://")
            {
                return (Some(val.to_string()), saw_socks);
            }
        }
    }
    (None, saw_socks)
}

#[cfg(any(target_os = "macos", test))]
fn parse_scutil_http_proxy(output: &str) -> (Option<String>, bool) {
    let mut http_en = false;
    let mut http_host: Option<String> = None;
    let mut http_port: Option<u16> = None;
    let mut https_en = false;
    let mut https_host: Option<String> = None;
    let mut https_port: Option<u16> = None;
    let mut socks_en = false;

    for raw in output.lines() {
        let Some((key, val)) = raw.trim().split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "HTTPEnable" => http_en = val == "1",
            "HTTPProxy" if !val.is_empty() => http_host = Some(val.to_string()),
            "HTTPPort" => http_port = val.parse().ok(),
            "HTTPSEnable" => https_en = val == "1",
            "HTTPSProxy" if !val.is_empty() => https_host = Some(val.to_string()),
            "HTTPSPort" => https_port = val.parse().ok(),
            "SOCKSEnable" => socks_en = val == "1",
            _ => {}
        }
    }

    if https_en {
        if let (Some(host), Some(port)) = (https_host, https_port) {
            return (Some(format!("http://{host}:{port}")), socks_en);
        }
    }
    if http_en {
        if let (Some(host), Some(port)) = (http_host, http_port) {
            return (Some(format!("http://{host}:{port}")), socks_en);
        }
    }
    (None, socks_en)
}

fn no_proxy_bypasses(url: &str, no_proxy_raw: Option<&str>) -> bool {
    let Some(raw) = no_proxy_raw else {
        return false;
    };
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if token == "*" {
            return true;
        }
        let pat = token.trim_start_matches('.').to_ascii_lowercase();
        if host == pat || host.ends_with(&format!(".{pat}")) {
            return true;
        }
    }
    false
}

fn resolve_proxy_for_url(url: &str) -> (Option<ureq::Proxy>, bool) {
    let no_proxy = std::env::var("NO_PROXY")
        .ok()
        .or_else(|| std::env::var("no_proxy").ok());
    if no_proxy_bypasses(url, no_proxy.as_deref()) {
        return (None, false);
    }
    const KEYS: &[&str] = &[
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];
    let owned: Vec<(&str, String)> = KEYS
        .iter()
        .filter_map(|&k| std::env::var(k).ok().map(|v| (k, v)))
        .collect();
    let pairs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (mut chosen, mut saw_socks) = select_http_proxy_from_pairs(&pairs);

    #[cfg(target_os = "macos")]
    if chosen.is_none() {
        if let Ok(output) = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .output()
        {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let (sys_proxy, sys_socks) = parse_scutil_http_proxy(&text);
                chosen = sys_proxy;
                saw_socks |= sys_socks;
            }
        }
    }

    let proxy = chosen.and_then(|uri| ureq::Proxy::new(&uri).ok());
    (proxy, saw_socks)
}

/// 发一次 GET 并返回字节（支持 HTTP/HTTPS 代理与字节上限防护）。
///
/// One GET request returning bounded bytes (with HTTP/HTTPS proxy resolution).
fn http_get_bytes(
    url: &str,
    accept: &str,
    timeout: Duration,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    let (proxy, saw_socks) = resolve_proxy_for_url(url);
    let has_http_proxy = proxy.is_some();
    let config = ureq::config::Config::builder()
        .timeout_global(Some(timeout))
        .proxy(proxy)
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        // GitHub 的 API 要求带 User-Agent。
        // GitHub's API requires a User-Agent.
        .header("User-Agent", "SculkBedrock")
        .header("Accept", accept)
        .call()
        .map_err(|e| {
            if !has_http_proxy && saw_socks {
                format!("请求 {url} 失败: {e}（检测到仅配置了 SOCKS 代理，请同时启用/设置 HTTPS_PROXY HTTP 代理端口）")
            } else {
                format!("请求 {url} 失败: {e}")
            }
        })?;
    response
        .body_mut()
        .with_config()
        .limit(max_bytes)
        .read_to_vec()
        .map_err(|e| format!("读取响应失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sc-pack-dl-{name}"));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 造一个和 GitHub zipball 同构的最小压缩包。
    fn zipball(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default();
            for (name, body) in entries {
                writer.start_file(*name, options).expect("zip entry");
                writer.write_all(body).expect("zip write");
            }
            writer.finish().expect("zip finish");
        }
        buffer.into_inner()
    }

    /// 真实 GitHub 连通性检查（需要网络，默认跳过）。
    ///
    /// Live GitHub connectivity check (requires network, ignored by default).
    ///
    /// 手动运行：`cargo test -p sc_bootstrap --lib list_remote_packs_from_github -- --ignored --nocapture`
    #[test]
    #[ignore = "requires network"]
    fn list_remote_packs_from_github() {
        let packs = list_remote_packs(std::time::Duration::from_secs(8))
            .expect("GitHub 版本包列表必须可解析");
        assert!(
            packs.iter().any(|p| p.name == "Vanilla-1.26.40"),
            "实际列表：{packs:?}"
        );
        eprintln!("remote packs: {packs:?}");
    }

    /// 真实下载 + 解包检查（需要网络，默认跳过）。
    ///
    /// Live download + extraction check (requires network, ignored by default).
    #[test]
    #[ignore = "requires network"]
    fn download_pack_from_github() {
        let root = TempDir::new("live-download");
        let dest = download_pack(
            "Vanilla-1.26.40",
            &root.0,
            std::time::Duration::from_secs(180),
        )
        .expect("GitHub 版本包必须能下载并解包");
        assert!(dest.join("manifest.json").is_file());
        assert!(dest.join("behavior_packs").is_dir());
        assert!(dest.join("definitions").is_dir());
        assert!(has_local_pack(&root.0));
        eprintln!("downloaded pack: {}", dest.display());
    }

    #[test]
    fn extract_pack_writes_only_the_named_directory() {
        let root = TempDir::new("extract");
        let bytes = zipball(&[
            (
                "VersionPacks-main/Vanilla-1.26.40/manifest.json",
                br#"{"name":"vanilla"}"#,
            ),
            (
                "VersionPacks-main/Vanilla-1.26.40/behavior_packs/vanilla/x.json",
                b"{}",
            ),
            ("VersionPacks-main/Other-1.0/manifest.json", b"{}"),
            ("VersionPacks-main/README.md", b"readme"),
        ]);

        let dest = extract_pack(&bytes, "Vanilla-1.26.40", &root.0).expect("extract");
        assert_eq!(dest, root.0.join("Vanilla-1.26.40"));
        assert!(dest.join("manifest.json").is_file());
        assert!(dest
            .join("behavior_packs/vanilla/x.json")
            .is_file());
        // 其它包与根目录文件不得落盘。
        assert!(!root.0.join("Other-1.0").exists());
        assert!(!root.0.join("README.md").exists());
        assert!(has_local_pack(&root.0), "解出的包必须被识别为本地包");
    }

    #[test]
    fn extract_pack_rejects_missing_directory_and_bad_names() {
        let root = TempDir::new("extract-bad");
        let bytes = zipball(&[("VersionPacks-main/Other/manifest.json", b"{}")]);
        let error = extract_pack(&bytes, "Vanilla-1.26.40", &root.0).expect_err("缺包必须报错");
        assert!(error.contains("没有找到版本包目录"), "实际错误：{error}");

        for bad in ["", "../escape", "a/b"] {
            assert!(
                extract_pack(&bytes, bad, &root.0).is_err(),
                "非法包名 {bad:?} 必须被拒绝"
            );
        }
    }

    #[test]
    fn extract_pack_skips_path_traversal_entries() {
        let root = TempDir::new("extract-traversal");
        let bytes = zipball(&[
            ("VersionPacks-main/Pack/manifest.json", b"{}"),
            ("VersionPacks-main/Pack/../../escaped.txt", b"bad"),
        ]);
        extract_pack(&bytes, "Pack", &root.0).expect("extract");
        assert!(root.0.join("Pack/manifest.json").is_file());
        assert!(!root.0.parent().unwrap().join("escaped.txt").exists());
    }

    #[test]
    fn download_extract_allows_leftover_shell_but_never_overwrites_a_pack() {
        let root = TempDir::new("leftover");
        let bytes = zipball(&[
            (
                "VersionPacks-main/Pack/manifest.json",
                br#"{"name":"pack"}"#,
            ),
            ("VersionPacks-main/Pack/behavior_packs/p/x.json", b"{}"),
        ]);
        // 上一轮残留的空目录：可以解包。
        std::fs::create_dir_all(root.0.join("Pack/behavior_packs")).expect("shell");
        extract_pack(&bytes, "Pack", &root.0).expect("extract into leftover shell");
        assert!(root.0.join("Pack/manifest.json").is_file());

        // 已有可用包：拒绝覆盖（保留原文件）。
        std::fs::write(root.0.join("Pack/manifest.json"), b"ORIGINAL").expect("manifest");
        // 直接验证 download_pack 的前置判断不依赖网络：用一个已存在的 manifest 目录。
        // extract_pack 本身不检查（供调用方决定），所以这里只确认 has_local_pack 能识别。
        assert!(has_local_pack(&root.0));
    }

    #[test]
    fn has_local_pack_requires_a_manifest() {
        let root = TempDir::new("local-pack");
        assert!(!has_local_pack(&root.0), "空目录没有版本包");
        let pack = root.0.join("SomePack");
        std::fs::create_dir_all(&pack).expect("pack dir");
        assert!(!has_local_pack(&root.0), "没有 manifest.json 不算版本包");
        // Dot-dirs (like .tmp-SomePack) must not count even with manifest.json.
        let hidden = root.0.join(".tmp-SomePack");
        std::fs::create_dir_all(&hidden).expect("hidden dir");
        std::fs::write(hidden.join("manifest.json"), b"{}").expect("hidden manifest");
        assert!(!has_local_pack(&root.0), "隐藏目录不算可用版本包");
        std::fs::write(pack.join("manifest.json"), b"{}").expect("manifest");
        assert!(has_local_pack(&root.0), "有 manifest.json 才算版本包");

        // Packed .scver / .zip archives also count as local packs.
        let zip_root = TempDir::new("local-zip-pack");
        std::fs::write(zip_root.0.join("Vanilla-1.26.40.scver"), b"zip").expect("scver");
        assert!(has_local_pack(&zip_root.0));
    }

    #[test]
    fn proxy_selection_prefers_http_over_socks_all_proxy_and_parses_scutil() {
        // Clash/V2Ray commonly export ALL_PROXY=socks5://... alongside https_proxy=http://...
        let (chosen, saw_socks) = select_http_proxy_from_pairs(&[
            ("ALL_PROXY", "socks5://127.0.0.1:7890"),
            ("https_proxy", "http://127.0.0.1:7890"),
        ]);
        assert_eq!(chosen.as_deref(), Some("http://127.0.0.1:7890"));
        assert!(!saw_socks);

        let (chosen_only_socks, saw_socks_only) =
            select_http_proxy_from_pairs(&[("ALL_PROXY", "socks5://127.0.0.1:7890")]);
        assert_eq!(chosen_only_socks, None);
        assert!(saw_socks_only);

        let scutil_out = r#"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
}
"#;
        assert_eq!(
            parse_scutil_http_proxy(scutil_out),
            (Some("http://127.0.0.1:7890".to_string()), true)
        );
        assert!(no_proxy_bypasses(
            "https://api.github.com/repos/x",
            Some("localhost,.github.com")
        ));
        assert!(!no_proxy_bypasses(
            "https://api.github.com/repos/x",
            Some("localhost,127.0.0.1")
        ));
    }

    #[test]
    fn list_packs_from_zipball_finds_only_manifest_dirs() {
        let bytes = zipball(&[
            ("VersionPacks-main/Vanilla-1.26.40/manifest.json", b"{}"),
            ("VersionPacks-main/Vanilla-1.26.40/a.json", b"{}"),
            ("VersionPacks-main/Vanilla-1.27.0/manifest.json", b"{}"),
            ("VersionPacks-main/.github/manifest.json", b"{}"),
            ("VersionPacks-main/NoManifest/other.txt", b"x"),
        ]);
        let packs = list_packs_from_zipball(&bytes).expect("zip list");
        assert_eq!(
            packs,
            vec![
                RemotePack {
                    name: "Vanilla-1.26.40".to_string()
                },
                RemotePack {
                    name: "Vanilla-1.27.0".to_string()
                },
            ]
        );
    }

    #[test]
    fn extract_pack_atomic_replaces_shell_and_refuses_existing_manifest() {
        let root = TempDir::new("atomic");
        let bytes = zipball(&[
            ("VersionPacks-main/Pack/manifest.json", br#"{"ok":true}"#),
            ("VersionPacks-main/Pack/sub/data.json", b"{}"),
        ]);
        std::fs::create_dir_all(root.0.join("Pack/stale")).expect("shell");
        let dest = extract_pack_atomic(&bytes, "Pack", &root.0).expect("atomic extract");
        assert!(dest.join("manifest.json").is_file());
        assert!(dest.join("sub/data.json").is_file());
        assert!(!root.0.join(".tmp-Pack").exists(), "staging dir cleaned up");

        let err = extract_pack_atomic(&bytes, "Pack", &root.0)
            .expect_err("refuses overwrite when manifest exists");
        assert!(err.contains("拒绝覆盖"));
    }

    #[test]
    fn github_mirror_prefix_normalizes_and_rewrites_zipball_url() {
        assert_eq!(normalize_mirror_prefix(""), None);
        assert_eq!(normalize_mirror_prefix("   "), None);
        assert_eq!(normalize_mirror_prefix("ftp://bad.mirror"), None);
        assert_eq!(normalize_mirror_prefix("ghfast.top"), None);
        assert_eq!(
            normalize_mirror_prefix("https://gh-proxy.org"),
            Some("https://gh-proxy.org/".to_string())
        );
        assert_eq!(
            normalize_mirror_prefix(" https://ghfast.top/// "),
            Some("https://ghfast.top/".to_string())
        );

        assert_eq!(build_zipball_url(None), REPO_ZIPBALL);
        assert_eq!(build_zipball_url(Some("")), REPO_ZIPBALL);
        assert_eq!(
            build_zipball_url(Some("https://gh-proxy.org")),
            format!("https://gh-proxy.org/{REPO_ARCHIVE_ZIP}")
        );
        assert_eq!(
            build_zipball_url(Some("https://ghfast.top/")),
            format!("https://ghfast.top/{REPO_ARCHIVE_ZIP}")
        );
    }
}
