//! Zero-dependency Structured Data & Lockfile Diff projection engine.
//!
//! - **Lockfiles** (`Cargo.lock`, `uv.lock`, `poetry.lock`, `package-lock.json`,
//!   `pnpm-lock.yaml`, `yarn.lock`, `go.sum`): default to **Smart Dependency
//!   Delta View** (`default_smart = true`), toggleable to raw text via `x`.
//! - **Config / Data** (`.json`, `.jsonc`, `.toml`, `.yaml`, `.yml`, `.csv`,
//!   `.tsv`): default to **Raw Editable Diff** (`default_smart = false`),
//!   toggleable to canonical key-sorted / column-aligned Smart View via `x`.

pub mod csv;
pub mod json;
pub mod lockfile;
pub mod toml_yaml;

use std::path::Path;

/// Maximum input size (per side) accepted for structured parsing (10 MiB).
pub const MAX_STRUCTURED_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum StructuredFormat {
    CargoLock = 1,
    UvLock = 2,
    PoetryLock = 3,
    PackageLockJson = 4,
    PnpmLockYaml = 5,
    YarnLock = 6,
    GoSum = 7,
    Json = 10,
    Jsonc = 11,
    Toml = 12,
    Yaml = 13,
    Csv = 14,
    Tsv = 15,
}

impl StructuredFormat {
    pub const fn is_lockfile(self) -> bool {
        matches!(
            self,
            Self::CargoLock
                | Self::UvLock
                | Self::PoetryLock
                | Self::PackageLockJson
                | Self::PnpmLockYaml
                | Self::YarnLock
                | Self::GoSum
        )
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::CargoLock => "Cargo.lock",
            Self::UvLock => "uv.lock",
            Self::PoetryLock => "poetry.lock",
            Self::PackageLockJson => "package-lock.json",
            Self::PnpmLockYaml => "pnpm-lock.yaml",
            Self::YarnLock => "yarn.lock",
            Self::GoSum => "go.sum",
            Self::Json => "json",
            Self::Jsonc => "jsonc",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredProjection {
    pub format: StructuredFormat,
    pub left_text: String,
    pub right_text: String,
    pub summary: String,
    pub reordered_hidden: usize,
    pub default_smart: bool,
}

/// Detect whether `path` is a supported lockfile or structured data format.
pub fn detect_structured_format(path: &str) -> Option<StructuredFormat> {
    let p = Path::new(path);
    let fname = p.file_name()?.to_str()?;
    match fname {
        "Cargo.lock" => return Some(StructuredFormat::CargoLock),
        "uv.lock" => return Some(StructuredFormat::UvLock),
        "poetry.lock" => return Some(StructuredFormat::PoetryLock),
        "package-lock.json" | "npm-shrinkwrap.json" => {
            return Some(StructuredFormat::PackageLockJson)
        }
        "pnpm-lock.yaml" => return Some(StructuredFormat::PnpmLockYaml),
        "yarn.lock" => return Some(StructuredFormat::YarnLock),
        "go.sum" => return Some(StructuredFormat::GoSum),
        _ => {}
    }
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "json" => Some(StructuredFormat::Json),
        "jsonc" => Some(StructuredFormat::Jsonc),
        "toml" => Some(StructuredFormat::Toml),
        "yaml" | "yml" => Some(StructuredFormat::Yaml),
        "csv" => Some(StructuredFormat::Csv),
        "tsv" => Some(StructuredFormat::Tsv),
        _ => None,
    }
}

/// Project `left_text` and `right_text` into a canonical Smart Structured View.
/// Returns `None` if unsupported, oversized, or malformed (caller falls back
/// silently to raw text diff).
pub fn project_structured(
    path: &str,
    left_text: &str,
    right_text: &str,
) -> Option<StructuredProjection> {
    if left_text.len() > MAX_STRUCTURED_BYTES || right_text.len() > MAX_STRUCTURED_BYTES {
        return None;
    }
    let format = detect_structured_format(path)?;
    let default_smart = format.is_lockfile();

    let (left_out, right_out, summary, reordered_hidden) = match format {
        StructuredFormat::CargoLock | StructuredFormat::UvLock | StructuredFormat::PoetryLock => {
            let l = lockfile::parse_toml_lockfile(left_text);
            let r = lockfile::parse_toml_lockfile(right_text);
            if l.is_empty() && r.is_empty() {
                return None;
            }
            let (lo, ro, s) = lockfile::format_lockfile_diff(format.label(), &l, &r);
            (lo, ro, s, 0)
        }
        StructuredFormat::PackageLockJson => {
            let l = if left_text.trim().is_empty() {
                lockfile::PkgMap::new()
            } else {
                lockfile::parse_package_lock_json(left_text)?
            };
            let r = if right_text.trim().is_empty() {
                lockfile::PkgMap::new()
            } else {
                lockfile::parse_package_lock_json(right_text)?
            };
            let (lo, ro, s) = lockfile::format_lockfile_diff(format.label(), &l, &r);
            (lo, ro, s, 0)
        }
        StructuredFormat::PnpmLockYaml => {
            let l = lockfile::parse_pnpm_lock_yaml(left_text);
            let r = lockfile::parse_pnpm_lock_yaml(right_text);
            if l.is_empty() && r.is_empty() {
                return None;
            }
            let (lo, ro, s) = lockfile::format_lockfile_diff(format.label(), &l, &r);
            (lo, ro, s, 0)
        }
        StructuredFormat::YarnLock => {
            let l = lockfile::parse_yarn_lock(left_text);
            let r = lockfile::parse_yarn_lock(right_text);
            if l.is_empty() && r.is_empty() {
                return None;
            }
            let (lo, ro, s) = lockfile::format_lockfile_diff(format.label(), &l, &r);
            (lo, ro, s, 0)
        }
        StructuredFormat::GoSum => {
            let l = lockfile::parse_go_sum(left_text);
            let r = lockfile::parse_go_sum(right_text);
            if l.is_empty() && r.is_empty() {
                return None;
            }
            let (lo, ro, s) = lockfile::format_lockfile_diff(format.label(), &l, &r);
            (lo, ro, s, 0)
        }
        StructuredFormat::Json => json::project_json(left_text, right_text, false)?,
        StructuredFormat::Jsonc => json::project_json(left_text, right_text, true)?,
        StructuredFormat::Toml => toml_yaml::project_toml(left_text, right_text)?,
        StructuredFormat::Yaml => toml_yaml::project_yaml(left_text, right_text)?,
        StructuredFormat::Csv => csv::project_csv(left_text, right_text, false)?,
        StructuredFormat::Tsv => csv::project_csv(left_text, right_text, true)?,
    };

    Some(StructuredProjection {
        format,
        left_text: left_out,
        right_text: right_out,
        summary,
        reordered_hidden,
        default_smart,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_lock_dependency_delta_and_hash_warning() {
        let left = r#"
[[package]]
name = "serde"
version = "1.0.215"
checksum = "aaa"

[[package]]
name = "syn"
version = "1.0.109"
checksum = "bbb"

[[package]]
name = "suspect"
version = "0.5.0"
checksum = "oldhash"

[[package]]
name = "oldpkg"
version = "0.1.0"
"#;
        let right = r#"
[[package]]
name = "serde"
version = "1.0.219"
checksum = "aaa2"

[[package]]
name = "syn"
version = "2.0.90"
checksum = "bbb2"

[[package]]
name = "suspect"
version = "0.5.0"
checksum = "newhash"

[[package]]
name = "resvg"
version = "0.45.0"
"#;
        let p = project_structured("Cargo.lock", left, right).expect("cargo lock projection");
        assert!(p.default_smart);
        assert!(p.right_text.contains("[MAJOR]"));
        assert!(p.right_text.contains("[patch]"));
        assert!(p.right_text.contains("[+new]"));
        assert!(p.right_text.contains("hash/source changed"));
        assert!(p.left_text.contains("oldpkg"));
        assert!(p.summary.contains("↑2") && p.summary.contains("+1") && p.summary.contains("-1"));
    }

    #[test]
    fn json_hides_reordered_keys_and_annotates_type_changes() {
        let left = r#"{"z": 1, "a": "42", "m": true}"#;
        let right = r#"{"a": 42, "m": true, "z": 1}"#;
        let p = project_structured("config.json", left, right).expect("json projection");
        assert!(!p.default_smart);
        assert!(p.reordered_hidden > 0);
        assert!(p.left_text.contains("/* string */"));
        assert!(p.right_text.contains("/* number */"));
        // Malformed JSON bails cleanly to None
        assert!(project_structured("broken.json", "{bad", "{}").is_none());
    }

    #[test]
    fn toml_yaml_csv_and_package_lock_projections() {
        let tl = "[a]\nx = 1\n[b]\ny = 2\n";
        let tr = "[b]\ny = 2\n[a]\nx = 3\n";
        let tp = project_structured("Cargo.toml", tl, tr).expect("toml");
        assert!(tp.reordered_hidden > 0);

        let yl = "b: 2\na: 1\n";
        let yr = "a: 1\nb: 3\n";
        let yp = project_structured("ci.yml", yl, yr).expect("yaml");
        assert!(yp.reordered_hidden > 0);
        // Exotic YAML anchor falls back safely
        assert!(project_structured("ci.yml", "a: &ref\n  x: 1\n", "a: 1\n").is_none());

        let cl = "id,name,val\n1,alpha,100\n";
        let cr = "id,name,val,extra\n1,alpha,120,ok\n";
        let cp = project_structured("data.csv", cl, cr).expect("csv");
        assert!(cp.left_text.contains("+col:extra"));
        assert!(cp.right_text.contains("│"));

        let pl_l = r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},"node_modules/chalk":{"version":"4.1.0"}}}"#;
        let pl_r = r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},"node_modules/chalk":{"version":"5.3.0"}}}"#;
        let plp = project_structured("package-lock.json", pl_l, pl_r).expect("package-lock");
        assert!(plp.default_smart);
        assert!(plp.right_text.contains("[MAJOR]"));
    }

    #[test]
    fn structured_view_does_not_drop_data() {
        // TOML super-table header after its sub-table keeps both.
        let tl = "[a.b]\nx = 1\n[a]\ny = 2\n";
        let tp = project_structured("Cargo.toml", tl, tl).expect("toml supertable");
        assert!(tp.left_text.contains("x: 1"), "{}", tp.left_text);
        assert!(tp.left_text.contains("y: 2"), "{}", tp.left_text);

        // JSON duplicate keys are all shown in the canonical view.
        let jl = r#"{"a": 1, "a": 2}"#;
        let jp = project_structured("config.json", jl, jl).expect("json duplicates");
        assert_eq!(jp.left_text.matches("\"a\"").count(), 2, "{}", jp.left_text);

        // A lone quoted empty CSV row survives, with and without newline.
        let cp = project_structured("data.csv", "\"\"", "\"\"\n").expect("csv empty row");
        assert_eq!(cp.left_text.lines().count(), cp.right_text.lines().count());

        // A quoted multiline cell stays on one aligned row.
        let cl = "id,note\n1,\"line1\nline2\"\n";
        let mp = project_structured("data.csv", cl, cl).expect("csv multiline");
        assert!(mp.left_text.contains("line1\\nline2"), "{}", mp.left_text);
        assert_eq!(mp.left_text.lines().count(), 3, "{}", mp.left_text);

        // Removing one of two identical header columns is a schema change.
        let sp = project_structured("data.csv", "a,a\n1,2\n", "a\n1\n").expect("csv dup header");
        assert!(sp.left_text.contains("-col:a"), "{}", sp.left_text);
    }

    #[test]
    fn pnpm_lock_v9_inline_resolution_integrity_and_snapshots_dedup() {
        let left = r#"
lockfileVersion: '9.0'
packages:
  ms@2.0.0:
    resolution: {integrity: sha512-AAAAoldhash==}
  express@4.18.2:
    resolution: {integrity: 'sha512-EXPROLD=='}
  '@types/node@20.11.0':
    resolution: {integrity: "sha512-NODE20=="}
snapshots:
  ms@2.0.0: {}
  express@4.18.2:
    dependencies:
      ms: 2.0.0
  '@types/node@20.11.0(undici-types@5.26.5)': {}
"#;
        let right = r#"
lockfileVersion: '9.0'
packages:
  ms@2.0.0:
    resolution: {integrity: sha512-BBBBnewhash==}
  express@5.0.0:
    resolution: {integrity: 'sha512-EXPRNEW=='}
  '@types/node@20.11.0':
    resolution: {integrity: "sha512-NODE20=="}
snapshots:
  ms@2.0.0: {}
  express@5.0.0:
    dependencies:
      ms: 2.0.0
  '@types/node@20.11.0(undici-types@5.26.5)': {}
"#;
        let p = project_structured("pnpm-lock.yaml", left, right).expect("pnpm v9 projection");
        assert!(p.default_smart);
        assert!(
            p.right_text
                .contains("Checksum / Source Changed (same version) (1)"),
            "{}",
            p.right_text
        );
        assert!(
            p.right_text.contains("ms") && p.right_text.contains("hash/source changed"),
            "{}",
            p.right_text
        );
        // snapshots must not create a duplicate empty-checksum entry for express
        assert!(p.right_text.contains("[MAJOR]"), "{}", p.right_text);
        assert!(!p.right_text.contains("[multi]"), "{}", p.right_text);
        assert!(!p.right_text.contains("4.18.2, 4.18.2"), "{}", p.left_text);
        assert!(p.summary.contains("⚠1") && p.summary.contains("↑1"), "{}", p.summary);
        // @types/node is unchanged
        assert!(p.right_text.contains("Unchanged: 1 packages"), "{}", p.right_text);
    }

    #[test]
    fn pnpm_lock_v6_tarball_git_block_resolution_and_integrity_dep() {
        let left = r#"
lockfileVersion: '6.0'
packages:
  /foo@1.0.0:
    resolution: {integrity: sha512-SAME==, tarball: 'https://registry.example.com/a,b/foo-1.0.0.tgz'}
  /gitpkg@1.0.0:
    resolution: {commit: 1111111, repo: https://github.com/org/gitpkg.git, type: git}
  /blockpkg@1.0.0:
    resolution:
      integrity: sha512-BLOCK1==
    dependencies:
      integrity: 1.0.0
"#;
        let right = r#"
lockfileVersion: '6.0'
packages:
  /foo@1.0.0:
    resolution: {integrity: sha512-SAME==, tarball: 'https://evil.example.com/a,b/foo-1.0.0.tgz'}
  /gitpkg@1.0.0:
    resolution: {commit: 2222222, repo: https://github.com/org/gitpkg.git, type: git}
  /blockpkg@1.0.0:
    resolution:
      integrity: sha512-BLOCK2==
    dependencies:
      integrity: 1.0.0
"#;
        let parsed_left = lockfile::parse_pnpm_lock_yaml(left);
        assert_eq!(
            parsed_left["foo"][0].source,
            "https://registry.example.com/a,b/foo-1.0.0.tgz"
        );
        assert_eq!(parsed_left["foo"][0].checksum, "sha512-SAME==");
        assert_eq!(
            parsed_left["gitpkg"][0].source,
            "https://github.com/org/gitpkg.git#1111111"
        );
        assert_eq!(parsed_left["blockpkg"][0].checksum, "sha512-BLOCK1==");

        let p = project_structured("pnpm-lock.yaml", left, right).expect("pnpm v6 projection");
        assert!(
            p.right_text
                .contains("Checksum / Source Changed (same version) (3)"),
            "{}",
            p.right_text
        );
        assert!(p.summary.contains("⚠3"), "{}", p.summary);
    }

    #[test]
    fn pnpm_lock_snapshots_only_or_before_packages() {
        let snap_only = "snapshots:\n  solo@1.2.3: {}\n";
        let m = lockfile::parse_pnpm_lock_yaml(snap_only);
        assert_eq!(m["solo"].len(), 1);
        assert_eq!(m["solo"][0].version, "1.2.3");

        let snap_first = "\
snapshots:
  ms@2.0.0: {}
packages:
  ms@2.0.0:
    resolution: {integrity: sha512-REAL==}
";
        let m2 = lockfile::parse_pnpm_lock_yaml(snap_first);
        assert_eq!(m2["ms"].len(), 1);
        assert_eq!(m2["ms"][0].checksum, "sha512-REAL==");
    }
}
