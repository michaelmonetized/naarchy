//! `plugin.toml`: what a plugin package declares, and the checks that keep a
//! package inside its own directory before Naarchy ever executes it.

use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

/// Supported protocol revisions this host speaks (`api = 1` and `api = 2`).
pub const API_V1: u32 = 1;
pub const API_V2: u32 = 2;
pub const MANIFEST_FILE: &str = "plugin.toml";
pub(crate) const MAX_MANIFEST_BYTES: usize = 16 * 1024;
const MAX_ARGS: usize = 16;
pub const MAX_PERMISSIONS: usize = 16;

/// Returns true for protocol revisions supported by this host (`api = 1` or `2`).
pub fn is_supported_api(api: u32) -> bool {
    matches!(api, API_V1 | API_V2)
}

/// Where a plugin's output appears.
/// - `live-activity` (`api = 1` or `2`): live activities on the island ears and
///   multi-activity drawer view.
/// - `home-widget` (`api = 2` only): compact native key/value card on Home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Slot {
    #[default]
    LiveActivity,
    HomeWidget,
}

impl Slot {
    pub fn as_str(self) -> &'static str {
        match self {
            Slot::LiveActivity => "live-activity",
            Slot::HomeWidget => "home-widget",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    Never,
    #[default]
    OnFailure,
    Always,
}

/// Process sandboxing mode declared in `plugin.toml`.
/// Defaults to `None` for backwards compatibility with existing `api = 1` / `api = 2` manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    #[default]
    None,
    Strict,
}

/// Explicit capability allowlist granted to `sandbox = "strict"` plugins.
/// Unknown permission names are rejected fail-closed at manifest parse time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub api: u32,
    /// Program to run, relative to the package directory. Never a shell line.
    pub exec: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub slot: Slot,
    #[serde(default)]
    pub restart: Restart,
    #[serde(default)]
    pub sandbox: SandboxMode,
    #[serde(default)]
    pub permissions: Vec<Permission>,
}

impl Manifest {
    pub fn has_permission(&self, perm: Permission) -> bool {
        self.permissions.contains(&perm)
    }
}

/// A manifest that passed validation, with the program resolved on disk.
#[derive(Debug, Clone)]
pub struct Package {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub program: PathBuf,
}

/// Plugin names double as directory names and activity namespaces.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// `exec` must name a file below the package: relative, no `..`, no root.
pub(crate) fn relative_inside(exec: &str) -> Option<PathBuf> {
    let path = Path::new(exec);
    if exec.is_empty() || path.is_absolute() || exec.chars().any(char::is_control) {
        return None;
    }
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

pub fn parse(text: &str) -> Result<Manifest, String> {
    // Return a static redacted error so malformed values/secrets in plugin.toml
    // are never echoed into `naarchy doctor`, `plugin list`, or logs.
    let manifest: Manifest =
        toml::from_str(text).map_err(|_| format!("invalid {MANIFEST_FILE}"))?;
    if !valid_name(&manifest.name) {
        return Err("name must be 1-64 characters of a-z, 0-9, '-' or '_'".into());
    }
    if !is_supported_api(manifest.api) {
        return Err(format!(
            "plugin speaks api {} but this Naarchy supports api {API_V1} or {API_V2}",
            manifest.api
        ));
    }
    if manifest.slot == Slot::HomeWidget && manifest.api < API_V2 {
        return Err("slot = \"home-widget\" requires api = 2".into());
    }
    if manifest.version.trim().is_empty() || manifest.version.len() > 32 {
        return Err("version must be 1-32 characters".into());
    }
    if relative_inside(&manifest.exec).is_none() {
        return Err("exec must be a relative path inside the plugin directory".into());
    }
    if manifest.args.len() > MAX_ARGS || manifest.args.iter().any(|a| a.len() > 256) {
        return Err(format!("at most {MAX_ARGS} args of 256 bytes each"));
    }
    if manifest.permissions.len() > MAX_PERMISSIONS {
        return Err(format!("at most {MAX_PERMISSIONS} permissions allowed"));
    }
    if !manifest.permissions.is_empty() && manifest.sandbox == SandboxMode::None {
        return Err("permissions requires sandbox = \"strict\"".into());
    }
    for (idx, perm) in manifest.permissions.iter().enumerate() {
        if manifest.permissions[..idx].contains(perm) {
            return Err("duplicate permission in manifest".into());
        }
    }
    Ok(manifest)
}

/// Group- or world-writable files could be swapped by another account
/// between install and launch, so the host refuses to execute them.
pub(crate) fn private_enough(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == crate::util::current_uid() && meta.mode() & 0o022 == 0
}

pub(crate) fn permission_error(label: &str, path: &Path) -> String {
    format!(
        "{label} must be owned by you and not group/world-writable (run: chmod go-w {})",
        path.display()
    )
}

/// Best-effort relative `exec` path from a package's `plugin.toml` (bounded,
/// `O_NOFOLLOW | O_NONBLOCK`), used by the loader snapshot to detect permission
/// or executable fixes on packages that previously failed `load()`.
pub(crate) fn peek_exec_rel(dir: &Path) -> Option<PathBuf> {
    let manifest_path = dir.join(MANIFEST_FILE);
    let bytes = crate::util::read_file_limited(&manifest_path, MAX_MANIFEST_BYTES, false).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let manifest = parse(&text).ok()?;
    relative_inside(&manifest.exec)
}

/// Validate a package directory: manifest, ownership, and the program file.
pub fn load(dir: &Path) -> Result<Package, String> {
    use std::os::unix::fs::PermissionsExt;

    let dir_meta = std::fs::symlink_metadata(dir).map_err(|e| format!("cannot read: {e}"))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err("not a directory".into());
    }
    if !private_enough(&dir_meta) {
        return Err(permission_error("directory", dir));
    }
    let manifest_path = dir.join(MANIFEST_FILE);
    let (bytes, meta) =
        crate::util::read_file_limited_with_meta(&manifest_path, MAX_MANIFEST_BYTES, false)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => format!("missing {MANIFEST_FILE}"),
                std::io::ErrorKind::InvalidData => {
                    format!("{MANIFEST_FILE} must be a regular file under 16 KiB")
                }
                _ => format!("{MANIFEST_FILE} must be a regular file ({error})"),
            })?;
    if !private_enough(&meta) {
        return Err(permission_error(MANIFEST_FILE, &manifest_path));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{MANIFEST_FILE} must be valid UTF-8"))?;
    let manifest = parse(&text)?;
    let rel_exec = relative_inside(&manifest.exec).expect("validated by parse");

    // Check every logical intermediate subdirectory before resolving symlinks,
    // so a group-writable subdir holding an internal symlink cannot bypass checks.
    if let Some(parent) = rel_exec.parent() {
        let mut cursor = dir.to_path_buf();
        for comp in parent.components() {
            if let Component::Normal(part) = comp {
                cursor.push(part);
                let step_meta = std::fs::symlink_metadata(&cursor)
                    .map_err(|_| format!("exec {} does not exist", manifest.exec))?;
                if step_meta.file_type().is_symlink()
                    || !step_meta.is_dir()
                    || !private_enough(&step_meta)
                {
                    return Err(permission_error("subdirectory", &cursor));
                }
            }
        }
    }

    let program = dir.join(&rel_exec);
    let canonical_dir = dir.canonicalize().map_err(|e| e.to_string())?;
    let canonical = program
        .canonicalize()
        .map_err(|_| format!("exec {} does not exist", manifest.exec))?;
    if canonical == canonical_dir || !canonical.starts_with(&canonical_dir) {
        return Err("exec resolves outside the plugin directory".into());
    }
    // Every canonical intermediate directory between package root and exec must also be private.
    let mut ancestor = canonical.parent();
    while let Some(step) = ancestor {
        if step == canonical_dir {
            break;
        }
        let step_meta = std::fs::symlink_metadata(step).map_err(|e| e.to_string())?;
        if !step_meta.is_dir() || !private_enough(&step_meta) {
            return Err(permission_error("subdirectory", step));
        }
        ancestor = step.parent();
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(format!("exec {} is not an executable file", manifest.exec));
    }
    if !private_enough(&meta) {
        return Err(permission_error("exec", &canonical));
    }
    Ok(Package {
        dir: canonical_dir,
        manifest,
        program: canonical,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name = "t3-live"
version = "0.1.0"
api = 1
exec = "bin/t3-live"
"#;

    #[test]
    fn minimal_manifest_parses_with_defaults() {
        let m = parse(GOOD).unwrap();
        assert_eq!(m.name, "t3-live");
        assert_eq!(m.slot, Slot::LiveActivity);
        assert_eq!(m.restart, Restart::OnFailure);
        assert_eq!(m.sandbox, SandboxMode::None);
        assert!(m.permissions.is_empty());
        assert!(m.args.is_empty());
    }

    #[test]
    fn sandbox_and_permissions_parse_and_fail_closed_with_redacted_errors() {
        // Explicit sandbox = "none" with empty permissions is valid for api 1 and api 2.
        let explicit_none = format!("{GOOD}\nsandbox = \"none\"\npermissions = []\n");
        let m_none = parse(&explicit_none).unwrap();
        assert_eq!(m_none.sandbox, SandboxMode::None);
        assert!(m_none.permissions.is_empty());

        // sandbox = "strict" works under both api = 1 and api = 2, with or without "network".
        for api_ver in [API_V1, API_V2] {
            let base = GOOD.replace("api = 1", &format!("api = {api_ver}"));
            let strict_empty = format!("{base}\nsandbox = \"strict\"\n");
            let m = parse(&strict_empty).unwrap();
            assert_eq!(m.api, api_ver);
            assert_eq!(m.sandbox, SandboxMode::Strict);
            assert!(!m.has_permission(Permission::Network));

            let strict_net = format!("{base}\nsandbox = \"strict\"\npermissions = [\"network\"]\n");
            let m_net = parse(&strict_net).unwrap();
            assert_eq!(m_net.sandbox, SandboxMode::Strict);
            assert_eq!(m_net.permissions, vec![Permission::Network]);
            assert!(m_net.has_permission(Permission::Network));
        }

        // Non-empty permissions require sandbox = "strict" (both omitted and explicit "none").
        for bad_none in [
            format!("{GOOD}\npermissions = [\"network\"]\n"),
            format!("{GOOD}\nsandbox = \"none\"\npermissions = [\"network\"]\n"),
        ] {
            let err = parse(&bad_none).unwrap_err();
            assert!(err.contains("sandbox = \"strict\""), "got {err}");
        }

        // Duplicate permissions and > MAX_PERMISSIONS are rejected with static redacted errors.
        let dup =
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"network\", \"network\"]\n");
        assert!(parse(&dup).unwrap_err().contains("duplicate permission"));
        let too_many_list = std::iter::repeat_n("\"network\"", MAX_PERMISSIONS + 1)
            .collect::<Vec<_>>()
            .join(", ");
        let too_many = format!("{GOOD}\nsandbox = \"strict\"\npermissions = [{too_many_list}]\n");
        assert!(parse(&too_many)
            .unwrap_err()
            .contains(&format!("at most {MAX_PERMISSIONS}")));

        // Unknown sandbox modes and unknown/malformed permission names fail closed with zero leaks.
        for bad in [
            format!("{GOOD}\nsandbox = \"secret-mode-1\"\n"),
            format!("{GOOD}\nsandbox = \"STRICT\"\n"),
            format!("{GOOD}\nsandbox = \"\"\n"),
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"secret-perm-2\"]\n"),
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"dbus-read\"]\n"),
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"NETWORK\"]\n"),
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"\"]\n"),
            format!("{GOOD}\nsandbox = \"strict\"\npermissions = [\"net\\nwork\"]\n"),
        ] {
            let err = parse(&bad).unwrap_err();
            assert_eq!(err, format!("invalid {MANIFEST_FILE}"), "input: {bad}");
            assert!(!err.contains("secret-"), "leaked secret in: {err}");
        }
    }

    #[test]
    fn names_are_directory_safe() {
        assert!(valid_name("t3-live"));
        assert!(valid_name("a_1"));
        for bad in ["", "-x", "T3", "a/b", "..", "a b", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn exec_cannot_escape_the_package() {
        for exec in ["/bin/sh", "../x", "bin/../../x", "", "."] {
            let text = GOOD.replace("bin/t3-live", exec);
            assert!(parse(&text).is_err(), "{exec:?}");
        }
        assert!(parse(&GOOD.replace("bin/t3-live", "./run")).is_ok());
    }

    #[test]
    fn api_v1_and_v2_are_accepted_while_other_versions_and_unknown_keys_are_rejected() {
        assert_eq!(parse(GOOD).unwrap().api, API_V1);
        assert_eq!(
            parse(&GOOD.replace("api = 1", "api = 2")).unwrap().api,
            API_V2
        );
        for bad_api in ["api = 0", "api = 3", "api = 99"] {
            let err = parse(&GOOD.replace("api = 1", bad_api)).unwrap_err();
            assert!(err.contains("supports api 1 or 2"), "got {err}");
        }
        for bad in [
            format!("{GOOD}\nshell = \"sk-secret-value-1\""),
            GOOD.replace("api = 1", "api = \"sk-secret-value-2\""),
            format!("{GOOD}\nslot = \"sk-secret-value-3\""),
        ] {
            let err = parse(&bad).unwrap_err();
            assert!(!err.contains("sk-secret-value"), "leaked secret in: {err}");
        }
    }

    #[test]
    fn home_widget_slot_requires_api_v2_and_preserves_sandbox_and_redaction() {
        // api = 2 + slot = "home-widget" succeeds (both unsandboxed and strict+network).
        let base_v2 = GOOD.replace("api = 1", "api = 2");
        let hw = parse(&format!("{base_v2}\nslot = \"home-widget\"\n")).unwrap();
        assert_eq!(hw.slot, Slot::HomeWidget);
        assert_eq!(hw.slot.as_str(), "home-widget");
        assert_eq!(hw.api, API_V2);

        let hw_strict = parse(&format!(
            "{base_v2}\nslot = \"home-widget\"\nsandbox = \"strict\"\npermissions = [\"network\"]\n"
        ))
        .unwrap();
        assert_eq!(hw_strict.slot, Slot::HomeWidget);
        assert_eq!(hw_strict.sandbox, SandboxMode::Strict);
        assert!(hw_strict.has_permission(Permission::Network));

        // api = 1 + slot = "home-widget" fails closed with clear static error.
        let err_v1 = parse(&format!("{GOOD}\nslot = \"home-widget\"\n")).unwrap_err();
        assert!(err_v1.contains("home-widget") && err_v1.contains("api = 2"));

        // Unsupported API version still reports the API error before the slot check.
        let err_api0 = parse(&format!(
            "{}\nslot = \"home-widget\"\n",
            GOOD.replace("api = 1", "api = 0")
        ))
        .unwrap_err();
        assert!(err_api0.contains("supports api 1 or 2"), "got {err_api0}");

        // Unknown / case-mismatched slots and unknown keys fail closed without leaking values.
        for bad in [
            format!("{base_v2}\nslot = \"HOME-WIDGET\"\n"),
            format!("{base_v2}\nslot = \"home_widget\"\n"),
            format!("{base_v2}\nslot = \"home-widget\"\ncss = \"secret-css-leak\"\n"),
        ] {
            let err = parse(&bad).unwrap_err();
            assert_eq!(err, format!("invalid {MANIFEST_FILE}"));
            assert!(!err.contains("secret-css-leak"));
        }
    }

    #[test]
    fn load_checks_the_program_on_disk() {
        use std::os::unix::fs::PermissionsExt;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir =
            std::env::temp_dir().join(format!("naarchy-plugin-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(dir.clone());
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(dir.join("bin"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let manifest_path = dir.join(MANIFEST_FILE);
        std::fs::write(&manifest_path, GOOD).unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load(&dir).unwrap_err().contains("does not exist"));
        let program = dir.join("bin/t3-live");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&dir).unwrap_err().contains("not an executable"));
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o766)).unwrap();
        assert!(load(&dir).unwrap_err().contains("chmod go-w"));
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Group/world-writable manifest is rejected with chmod go-w guidance.
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o664)).unwrap();
        let err = load(&dir).unwrap_err();
        assert!(err.contains("plugin.toml") && err.contains("chmod go-w"));
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o646)).unwrap();
        assert!(load(&dir).unwrap_err().contains("chmod go-w"));
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Oversized (>16 KiB) manifest is rejected before parsing.
        std::fs::write(
            &manifest_path,
            format!("{GOOD}\n# {}\n", "a".repeat(17_000)),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load(&dir).unwrap_err().contains("under 16 KiB"));

        // Symlinked manifest is refused via O_NOFOLLOW.
        let outside = dir.join("real-manifest.toml");
        std::fs::write(&outside, GOOD).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&manifest_path).unwrap();
        std::os::unix::fs::symlink(&outside, &manifest_path).unwrap();
        assert!(load(&dir).is_err());
        std::fs::remove_file(&manifest_path).unwrap();
        std::fs::remove_file(&outside).unwrap();
        std::fs::write(&manifest_path, GOOD).unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Group-writable intermediate subdirectory (bin/) is rejected.
        std::fs::set_permissions(dir.join("bin"), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(load(&dir).unwrap_err().contains("subdirectory"));
        std::fs::set_permissions(dir.join("bin"), std::fs::Permissions::from_mode(0o700)).unwrap();

        let package = load(&dir).unwrap();
        assert!(package.program.ends_with("bin/t3-live"));
        // A symlink pointing out of the package is refused.
        std::fs::remove_file(&program).unwrap();
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        assert!(load(&dir).unwrap_err().contains("outside"));
    }
}
