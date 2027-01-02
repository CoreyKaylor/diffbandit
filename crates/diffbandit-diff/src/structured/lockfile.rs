//! Zero-dependency lockfile parsers and Dependency Delta View formatter.
//!
//! Supports `Cargo.lock`, `uv.lock`, `poetry.lock`, `package-lock.json`,
//! `pnpm-lock.yaml`, `yarn.lock`, and `go.sum`.

use std::collections::{BTreeMap, BTreeSet};

use super::json::{parse_json, JsonVal};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PkgEntry {
    pub version: String,
    pub source: String,
    pub checksum: String,
}

pub type PkgMap = BTreeMap<String, Vec<PkgEntry>>;

fn insert_pkg(map: &mut PkgMap, name: String, entry: PkgEntry) {
    if name.is_empty() {
        return;
    }
    let list = map.entry(name).or_default();
    if !list.contains(&entry) {
        list.push(entry);
        list.sort();
    }
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        t[1..t.len().saturating_sub(1)].to_string()
    } else {
        t.to_string()
    }
}

/// Parse TOML `[[package]]` lockfiles (`Cargo.lock`, `uv.lock`, `poetry.lock`).
pub fn parse_toml_lockfile(src: &str) -> PkgMap {
    let mut map = PkgMap::new();
    let mut in_pkg = false;
    let mut name = String::new();
    let mut version = String::new();
    let mut source = String::new();
    let mut checksum = String::new();

    let flush = |map: &mut PkgMap,
                 name: &mut String,
                 version: &mut String,
                 source: &mut String,
                 checksum: &mut String| {
        if !name.is_empty() {
            insert_pkg(
                map,
                std::mem::take(name),
                PkgEntry {
                    version: std::mem::take(version),
                    source: std::mem::take(source),
                    checksum: std::mem::take(checksum),
                },
            );
        } else {
            version.clear();
            source.clear();
            checksum.clear();
        }
    };

    for raw in src.lines() {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t == "[[package]]" {
            flush(&mut map, &mut name, &mut version, &mut source, &mut checksum);
            in_pkg = true;
            continue;
        }
        if t.starts_with('[') {
            // Sub-table (e.g. `[package.source]` in uv.lock / poetry.lock) ends top fields
            if !t.starts_with("[package.") {
                flush(&mut map, &mut name, &mut version, &mut source, &mut checksum);
                in_pkg = false;
            }
            continue;
        }
        if !in_pkg {
            continue;
        }
        if let Some(eq) = t.find('=') {
            let k = t[..eq].trim();
            let v = unquote(&t[eq + 1..]);
            match k {
                "name" if name.is_empty() => name = v,
                "version" if version.is_empty() => version = v,
                "source" if source.is_empty() => source = v,
                "checksum" if checksum.is_empty() => checksum = v,
                _ => {}
            }
        }
    }
    flush(&mut map, &mut name, &mut version, &mut source, &mut checksum);
    map
}

/// Parse npm `package-lock.json` (lockfileVersion 1, 2, 3).
pub fn parse_package_lock_json(src: &str) -> Option<PkgMap> {
    let val = parse_json(src, false)?;
    let root = val.as_obj_map()?;
    let mut map = PkgMap::new();

    if let Some(JsonVal::Obj(pkgs)) = root.get("packages").copied() {
        for (k, v) in pkgs {
            if k.is_empty() {
                continue; // root project entry
            }
            let Some(obj) = v.as_obj_map() else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(|n| n.as_str())
                .map(String::from)
                .unwrap_or_else(|| {
                    k.rsplit("node_modules/")
                        .next()
                        .unwrap_or(k)
                        .to_string()
                });
            let version = obj
                .get("version")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let source = obj
                .get("resolved")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let checksum = obj
                .get("integrity")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            insert_pkg(&mut map, name, PkgEntry { version, source, checksum });
        }
        return Some(map);
    }

    fn collect_v1(deps: &[(String, JsonVal)], map: &mut PkgMap) {
        for (name, v) in deps {
            if let Some(obj) = v.as_obj_map() {
                let version = obj
                    .get("version")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let source = obj
                    .get("resolved")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let checksum = obj
                    .get("integrity")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                insert_pkg(map, name.clone(), PkgEntry { version, source, checksum });
                if let Some(JsonVal::Obj(nested)) = obj.get("dependencies").copied() {
                    collect_v1(nested, map);
                }
            }
        }
    }

    if let Some(JsonVal::Obj(deps)) = root.get("dependencies").copied() {
        collect_v1(deps, &mut map);
        return Some(map);
    }
    Some(map)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PnpmSection {
    None,
    Packages,
    Snapshots,
}

/// Split a top-level YAML mapping line (`key:` or `key: value`) into `(key, value)`,
/// respecting quoted keys and ignoring colons inside unquoted URLs (`https://`).
fn split_yaml_header_key(t: &str) -> Option<(&str, &str)> {
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] == b'\'' || bytes[0] == b'"' {
        let q = bytes[0];
        let mut i = 1;
        while i < bytes.len() {
            let b = bytes[i];
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                if q == b'\'' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                let rest = t[i + 1..].trim_start();
                let val = rest.strip_prefix(':')?;
                return Some((&t[..=i], val.trim()));
            }
            i += 1;
        }
        return None;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b':' && (i + 1 == bytes.len() || matches!(bytes[i + 1], b' ' | b'\t')) {
            return Some((t[..i].trim(), t[i + 1..].trim()));
        }
    }
    None
}

/// Parse a flat YAML flow mapping such as `{integrity: sha512-abc==, tarball: https://...}`
/// into `(key, value)` pairs.
fn parse_yaml_flow_map(raw: &str) -> Vec<(String, String)> {
    let s = raw.trim();
    let Some(start) = s.find('{') else {
        return Vec::new();
    };
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    let mut depth = 1usize;
    let mut end = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                if q == b'\'' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                quote = None;
            }
        } else {
            match b {
                b'\'' | b'"' => quote = Some(b),
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    let Some(end) = end else {
        return Vec::new();
    };
    let inner = &s[start + 1..end];
    let ibytes = inner.as_bytes();
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut j = 0usize;
    quote = None;
    depth = 0;

    let mut push_pair = |seg: &str| {
        let pair = seg.trim();
        if pair.is_empty() {
            return;
        }
        let pbytes = pair.as_bytes();
        let split_at = if pbytes[0] == b'\'' || pbytes[0] == b'"' {
            let q = pbytes[0];
            let mut k = 1;
            let mut found = None;
            while k < pbytes.len() {
                let b = pbytes[k];
                if q == b'"' && b == b'\\' {
                    k += 2;
                    continue;
                }
                if b == q {
                    if q == b'\'' && k + 1 < pbytes.len() && pbytes[k + 1] == b'\'' {
                        k += 2;
                        continue;
                    }
                    if let Some(rel) = pair[k + 1..].find(':') {
                        found = Some(k + 1 + rel);
                    }
                    break;
                }
                k += 1;
            }
            found
        } else {
            pair.find(':')
        };
        if let Some(colon) = split_at {
            let k = unquote(&pair[..colon]);
            let v = unquote(&pair[colon + 1..]);
            if !k.is_empty() {
                out.push((k, v));
            }
        }
    };

    while j < ibytes.len() {
        let b = ibytes[j];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                j += 2;
                continue;
            }
            if b == q {
                if q == b'\'' && j + 1 < ibytes.len() && ibytes[j + 1] == b'\'' {
                    j += 2;
                    continue;
                }
                quote = None;
            }
        } else {
            match b {
                b'\'' | b'"' => quote = Some(b),
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    push_pair(&inner[seg_start..j]);
                    seg_start = j + 1;
                }
                _ => {}
            }
        }
        j += 1;
    }
    push_pair(&inner[seg_start..]);
    out
}

/// Parse `pnpm-lock.yaml` (`packages:` and `snapshots:` sections, v6 & v9 keys
/// like `/foo@1.2.3:` or `foo@1.2.3:`).
pub fn parse_pnpm_lock_yaml(src: &str) -> PkgMap {
    let mut map = PkgMap::new();
    let mut section = PnpmSection::None;
    let mut in_resolution = false;
    let mut cur_name = String::new();
    let mut cur_ver = String::new();
    let mut cur_src = String::new();
    let mut cur_repo = String::new();
    let mut cur_commit = String::new();
    let mut cur_hash = String::new();

    #[allow(clippy::too_many_arguments)]
    let flush = |map: &mut PkgMap,
                 sec: PnpmSection,
                 n: &mut String,
                 v: &mut String,
                 s: &mut String,
                 repo: &mut String,
                 commit: &mut String,
                 h: &mut String| {
        if !n.is_empty() {
            let name = std::mem::take(n);
            let version = std::mem::take(v);
            let mut source = std::mem::take(s);
            let r = std::mem::take(repo);
            let c = std::mem::take(commit);
            let checksum = std::mem::take(h);
            if source.is_empty() {
                if !r.is_empty() && !c.is_empty() {
                    source = format!("{r}#{c}");
                } else if !r.is_empty() {
                    source = r;
                } else if !c.is_empty() {
                    source = c;
                }
            }
            match sec {
                PnpmSection::Packages => {
                    if !source.is_empty() || !checksum.is_empty() {
                        if let Some(list) = map.get_mut(&name) {
                            list.retain(|e| {
                                !(e.version == version
                                    && e.source.is_empty()
                                    && e.checksum.is_empty())
                            });
                        }
                    }
                    insert_pkg(
                        map,
                        name,
                        PkgEntry {
                            version,
                            source,
                            checksum,
                        },
                    );
                }
                PnpmSection::Snapshots => {
                    let already_present = map
                        .get(&name)
                        .is_some_and(|list| list.iter().any(|e| e.version == version));
                    if !already_present {
                        insert_pkg(
                            map,
                            name,
                            PkgEntry {
                                version,
                                source,
                                checksum,
                            },
                        );
                    }
                }
                PnpmSection::None => {}
            }
        } else {
            v.clear();
            s.clear();
            repo.clear();
            commit.clear();
            h.clear();
        }
    };

    let apply_resolution_field = |k: &str,
                                  v: String,
                                  cur_src: &mut String,
                                  cur_repo: &mut String,
                                  cur_commit: &mut String,
                                  cur_hash: &mut String| {
        match k {
            "integrity" => *cur_hash = v,
            "tarball" => *cur_src = v,
            "directory" if cur_src.is_empty() => *cur_src = format!("directory:{v}"),
            "repo" => *cur_repo = v,
            "commit" => *cur_commit = v,
            _ => {}
        }
    };

    for raw in src.lines() {
        let indent = raw.bytes().take_while(|&b| b == b' ').count();
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if indent == 0 {
            flush(
                &mut map,
                section,
                &mut cur_name,
                &mut cur_ver,
                &mut cur_src,
                &mut cur_repo,
                &mut cur_commit,
                &mut cur_hash,
            );
            in_resolution = false;
            section = match t {
                "packages:" => PnpmSection::Packages,
                "snapshots:" => PnpmSection::Snapshots,
                _ => PnpmSection::None,
            };
            continue;
        }
        if section == PnpmSection::None {
            continue;
        }
        if indent == 2 {
            if let Some((raw_key, _)) = split_yaml_header_key(t) {
                flush(
                    &mut map,
                    section,
                    &mut cur_name,
                    &mut cur_ver,
                    &mut cur_src,
                    &mut cur_repo,
                    &mut cur_commit,
                    &mut cur_hash,
                );
                in_resolution = false;
                let key = unquote(raw_key);
                let clean = key.trim_start_matches('/');
                // Strip peer-dep suffix `(react@18.2.0)`
                let base = clean.split('(').next().unwrap_or(clean);
                if let Some(at) = base.rfind('@') {
                    if at > 0 {
                        cur_name = base[..at].to_string();
                        cur_ver = base[at + 1..].to_string();
                    }
                }
            }
            continue;
        }
        if cur_name.is_empty() {
            continue;
        }
        if indent <= 4 {
            in_resolution = false;
        }
        if indent == 4 && t.starts_with("resolution:") {
            let rest = t.trim_start_matches("resolution:").trim();
            if rest.is_empty() || rest.starts_with('#') {
                in_resolution = true;
            } else {
                for (k, v) in parse_yaml_flow_map(rest) {
                    apply_resolution_field(
                        &k,
                        v,
                        &mut cur_src,
                        &mut cur_repo,
                        &mut cur_commit,
                        &mut cur_hash,
                    );
                }
            }
        } else if in_resolution && indent > 4 {
            if let Some((k, v)) = split_yaml_header_key(t) {
                apply_resolution_field(
                    &unquote(k),
                    unquote(v),
                    &mut cur_src,
                    &mut cur_repo,
                    &mut cur_commit,
                    &mut cur_hash,
                );
            }
        }
    }
    flush(
        &mut map,
        section,
        &mut cur_name,
        &mut cur_ver,
        &mut cur_src,
        &mut cur_repo,
        &mut cur_commit,
        &mut cur_hash,
    );
    map
}

/// Parse `yarn.lock` (v1 classic and v2+ Berry).
pub fn parse_yarn_lock(src: &str) -> PkgMap {
    let mut map = PkgMap::new();
    let mut cur_name = String::new();
    let mut cur_ver = String::new();
    let mut cur_src = String::new();
    let mut cur_hash = String::new();

    let flush = |map: &mut PkgMap, n: &mut String, v: &mut String, s: &mut String, h: &mut String| {
        if !n.is_empty() && !v.is_empty() {
            insert_pkg(
                map,
                std::mem::take(n),
                PkgEntry {
                    version: std::mem::take(v),
                    source: std::mem::take(s),
                    checksum: std::mem::take(h),
                },
            );
        } else {
            n.clear();
            v.clear();
            s.clear();
            h.clear();
        }
    };

    for raw in src.lines() {
        let indent = raw.bytes().take_while(|&b| b == b' ').count();
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if indent == 0 && t.ends_with(':') {
            flush(&mut map, &mut cur_name, &mut cur_ver, &mut cur_src, &mut cur_hash);
            let header = unquote(t.trim_end_matches(':'));
            if header == "__metadata" {
                continue;
            }
            let first = header.split(',').next().unwrap_or(&header).trim();
            let first = unquote(first);
            if let Some(at) = first.rfind('@') {
                if at > 0 {
                    cur_name = first[..at].to_string();
                }
            }
            continue;
        }
        if cur_name.is_empty() {
            continue;
        }
        if let Some(rest) = t.strip_prefix("version:") {
            cur_ver = unquote(rest);
        } else if let Some(rest) = t.strip_prefix("version ") {
            cur_ver = unquote(rest);
        } else if let Some(rest) = t.strip_prefix("resolved ") {
            cur_src = unquote(rest);
        } else if let Some(rest) = t.strip_prefix("resolution:") {
            cur_src = unquote(rest);
        } else if let Some(rest) = t.strip_prefix("integrity ") {
            cur_hash = unquote(rest);
        } else if let Some(rest) = t.strip_prefix("checksum:") {
            cur_hash = unquote(rest);
        }
    }
    flush(&mut map, &mut cur_name, &mut cur_ver, &mut cur_src, &mut cur_hash);
    map
}

/// Parse Go `go.sum`.
pub fn parse_go_sum(src: &str) -> PkgMap {
    let mut map = PkgMap::new();
    for raw in src.lines() {
        let mut parts = raw.split_whitespace();
        let Some(module) = parts.next() else { continue };
        let Some(ver) = parts.next() else { continue };
        let hash = parts.next().unwrap_or("");
        if ver.ends_with("/go.mod") {
            continue;
        }
        insert_pkg(
            &mut map,
            module.to_string(),
            PkgEntry {
                version: ver.to_string(),
                source: String::new(),
                checksum: hash.to_string(),
            },
        );
    }
    map
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let clean = v.trim().trim_start_matches('v');
    let core = clean.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let maj = it.next()?.parse().ok()?;
    let min = it.next().unwrap_or("0").parse().ok()?;
    let pat = it.next().unwrap_or("0").parse().ok()?;
    Some((maj, min, pat))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BumpKind {
    Major,
    Minor,
    Patch,
    Downgrade,
    Changed,
}

fn classify_bump(old_v: &str, new_v: &str) -> BumpKind {
    match (parse_semver(old_v), parse_semver(new_v)) {
        (Some(a), Some(b)) => {
            if b < a {
                BumpKind::Downgrade
            } else if b.0 > a.0 {
                BumpKind::Major
            } else if b.1 > a.1 {
                BumpKind::Minor
            } else if b.2 > a.2 {
                BumpKind::Patch
            } else {
                BumpKind::Changed
            }
        }
        _ => BumpKind::Changed,
    }
}

fn format_versions(entries: &[PkgEntry]) -> String {
    entries
        .iter()
        .map(|e| e.version.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Format two lockfile `PkgMap`s into an aligned Dependency Delta View.
pub fn format_lockfile_diff(label: &str, left: &PkgMap, right: &PkgMap) -> (String, String, String) {
    let mut all_names: BTreeSet<&str> = BTreeSet::new();
    for k in left.keys() {
        all_names.insert(k.as_str());
    }
    for k in right.keys() {
        all_names.insert(k.as_str());
    }

    let mut hash_only: Vec<(&str, String, String)> = Vec::new();
    let mut majors: Vec<(&str, String, String)> = Vec::new();
    let mut upgrades: Vec<(&str, String, String, &'static str)> = Vec::new();
    let mut added: Vec<(&str, String)> = Vec::new();
    let mut removed: Vec<(&str, String)> = Vec::new();
    let mut unchanged = 0usize;

    for name in all_names {
        match (left.get(name), right.get(name)) {
            (Some(a), Some(b)) if a == b => unchanged += 1,
            (Some(a), Some(b)) => {
                let va = format_versions(a);
                let vb = format_versions(b);
                if va == vb {
                    hash_only.push((name, va, vb));
                } else if a.len() == 1 && b.len() == 1 {
                    match classify_bump(&va, &vb) {
                        BumpKind::Major => majors.push((name, va, vb)),
                        BumpKind::Minor => upgrades.push((name, va, vb, "[minor]")),
                        BumpKind::Patch => upgrades.push((name, va, vb, "[patch]")),
                        BumpKind::Downgrade => upgrades.push((name, va, vb, "[downgrade]")),
                        BumpKind::Changed => upgrades.push((name, va, vb, "[changed]")),
                    }
                } else {
                    upgrades.push((name, va, vb, "[multi]"));
                }
            }
            (None, Some(b)) => added.push((name, format_versions(b))),
            (Some(a), None) => removed.push((name, format_versions(a))),
            (None, None) => {}
        }
    }

    let name_w = hash_only
        .iter()
        .map(|(n, _, _)| n.len())
        .chain(majors.iter().map(|(n, _, _)| n.len()))
        .chain(upgrades.iter().map(|(n, _, _, _)| n.len()))
        .chain(added.iter().map(|(n, _)| n.len()))
        .chain(removed.iter().map(|(n, _)| n.len()))
        .max()
        .unwrap_or(12)
        .clamp(12, 36);

    let mut left_lines: Vec<String> = Vec::new();
    let mut right_lines: Vec<String> = Vec::new();

    fn push_hdr(left: &mut Vec<String>, right: &mut Vec<String>, title: String) {
        left.push(title.clone());
        right.push(title);
    }

    if !hash_only.is_empty() {
        push_hdr(
            &mut left_lines,
            &mut right_lines,
            format!(
                "── ⚠ Checksum / Source Changed (same version) ({}) ──",
                hash_only.len()
            ),
        );
        for (n, va, vb) in &hash_only {
            left_lines.push(format!("  {n:<name_w$}  {va}  [old hash/source]"));
            right_lines.push(format!("  {n:<name_w$}  {vb}  [⚠ hash/source changed]"));
        }
    }

    if !majors.is_empty() {
        push_hdr(
            &mut left_lines,
            &mut right_lines,
            format!("── Major Upgrades ({}) ──", majors.len()),
        );
        for (n, va, vb) in &majors {
            left_lines.push(format!("  {n:<name_w$}  {va}"));
            right_lines.push(format!("  {n:<name_w$}  {vb}  [MAJOR]"));
        }
    }

    if !upgrades.is_empty() {
        push_hdr(
            &mut left_lines,
            &mut right_lines,
            format!("── Upgraded / Changed ({}) ──", upgrades.len()),
        );
        for (n, va, vb, tag) in &upgrades {
            left_lines.push(format!("  {n:<name_w$}  {va}"));
            right_lines.push(format!("  {n:<name_w$}  {vb}  {tag}"));
        }
    }

    if !added.is_empty() {
        push_hdr(
            &mut left_lines,
            &mut right_lines,
            format!("── Added ({}) ──", added.len()),
        );
        for (n, vb) in &added {
            right_lines.push(format!("  {n:<name_w$}  {vb}  [+new]"));
        }
    }

    if !removed.is_empty() {
        push_hdr(
            &mut left_lines,
            &mut right_lines,
            format!("── Removed ({}) ──", removed.len()),
        );
        for (n, va) in &removed {
            left_lines.push(format!("  {n:<name_w$}  {va}"));
        }
    }

    push_hdr(
        &mut left_lines,
        &mut right_lines,
        format!("── Unchanged: {unchanged} packages ──"),
    );

    let mut left_out = left_lines.join("\n");
    left_out.push('\n');
    let mut right_out = right_lines.join("\n");
    right_out.push('\n');

    let mut stat_parts = Vec::new();
    let up_n = majors.len() + upgrades.len();
    if up_n > 0 {
        stat_parts.push(format!("↑{up_n}"));
    }
    if !added.is_empty() {
        stat_parts.push(format!("+{}", added.len()));
    }
    if !removed.is_empty() {
        stat_parts.push(format!("-{}", removed.len()));
    }
    if !hash_only.is_empty() {
        stat_parts.push(format!("⚠{}", hash_only.len()));
    }
    let summary = if stat_parts.is_empty() {
        format!("{label} · no package changes ({unchanged} unchanged)")
    } else {
        format!("{label} · {}", stat_parts.join(" "))
    };
    (left_out, right_out, summary)
}
