//! Zero-dependency TOML and common-subset YAML canonicalizers.
//!
//! Both parse into an ordered tree, count reordered keys, and emit canonical
//! key-sorted output so reordered sections/keys produce zero diff noise.
//! Exotic YAML features (anchors `&`/`*`, merge keys `<<:`, custom tags `!Tag`)
//! return `None` so DiffBandit silently falls back to raw text diff.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Scalar(String),
    Array(Vec<Node>),
    Table(Vec<(String, Node)>),
}

fn set_path(root: &mut Vec<(String, Node)>, path: &[String], val: Node) -> Option<()> {
    if path.is_empty() {
        return None;
    }
    if path.len() == 1 {
        if let Some((_, slot)) = root.iter_mut().find(|(k, _)| k == &path[0]) {
            *slot = val;
        } else {
            root.push((path[0].clone(), val));
        }
        return Some(());
    }
    let pos = root.iter().position(|(k, _)| k == &path[0]);
    let idx = match pos {
        Some(i) => i,
        None => {
            root.push((path[0].clone(), Node::Table(Vec::new())));
            root.len() - 1
        }
    };
    match &mut root[idx].1 {
        Node::Table(children) => set_path(children, &path[1..], val),
        Node::Array(items) => {
            // Array-of-tables: descend into last table element.
            if let Some(Node::Table(children)) = items.last_mut() {
                set_path(children, &path[1..], val)
            } else {
                None
            }
        }
        Node::Scalar(_) => None,
    }
}

/// Create the table at `path` if it does not exist yet, preserving any
/// children already parsed. A super-table header may legally appear after
/// its sub-tables (`[a.b]` then `[a]`), and must not wipe them.
fn ensure_table_path(root: &mut Vec<(String, Node)>, path: &[String]) -> Option<()> {
    if path.is_empty() {
        return None;
    }
    let pos = root.iter().position(|(k, _)| k == &path[0]);
    let idx = match pos {
        Some(i) => i,
        None => {
            root.push((path[0].clone(), Node::Table(Vec::new())));
            root.len() - 1
        }
    };
    if path.len() == 1 {
        return match &root[idx].1 {
            Node::Table(_) | Node::Array(_) => Some(()),
            Node::Scalar(_) => None,
        };
    }
    match &mut root[idx].1 {
        Node::Table(children) => ensure_table_path(children, &path[1..]),
        Node::Array(items) => {
            if let Some(Node::Table(children)) = items.last_mut() {
                ensure_table_path(children, &path[1..])
            } else {
                None
            }
        }
        Node::Scalar(_) => None,
    }
}

fn push_array_table(root: &mut Vec<(String, Node)>, path: &[String]) -> Option<()> {
    if path.is_empty() {
        return None;
    }
    if path.len() == 1 {
        let pos = root.iter().position(|(k, _)| k == &path[0]);
        let idx = match pos {
            Some(i) => i,
            None => {
                root.push((path[0].clone(), Node::Array(Vec::new())));
                root.len() - 1
            }
        };
        if let Node::Array(arr) = &mut root[idx].1 {
            arr.push(Node::Table(Vec::new()));
            return Some(());
        }
        return None;
    }
    let pos = root.iter().position(|(k, _)| k == &path[0]);
    let idx = match pos {
        Some(i) => i,
        None => {
            root.push((path[0].clone(), Node::Table(Vec::new())));
            root.len() - 1
        }
    };
    match &mut root[idx].1 {
        Node::Table(children) => push_array_table(children, &path[1..]),
        Node::Array(items) => {
            if let Some(Node::Table(children)) = items.last_mut() {
                push_array_table(children, &path[1..])
            } else {
                None
            }
        }
        Node::Scalar(_) => None,
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_s = false;
    let mut in_d = false;
    let mut esc = false;
    for (i, ch) in line.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match ch {
            '\\' if in_d => esc = true,
            '"' if !in_s => in_d = !in_d,
            '\'' if !in_d => in_s = !in_s,
            '#' if !in_s && !in_d => return &line[..i],
            _ => {}
        }
    }
    line
}

fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut in_s = false;
    let mut in_d = false;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' && in_d {
            cur.push(ch);
            esc = true;
            continue;
        }
        if ch == '"' && !in_s {
            in_d = !in_d;
            cur.push(ch);
            continue;
        }
        if ch == '\'' && !in_d {
            in_s = !in_s;
            cur.push(ch);
            continue;
        }
        if !in_s && !in_d {
            match ch {
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                c if c == sep && depth == 0 => {
                    out.push(cur.trim().to_string());
                    cur.clear();
                    continue;
                }
                _ => {}
            }
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn parse_key_path(raw: &str) -> Option<Vec<String>> {
    let parts = split_top_level(raw.trim(), '.');
    if parts.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for p in parts {
        let t = p.trim();
        if t.is_empty() {
            return None;
        }
        let unq = if (t.starts_with('"') && t.ends_with('"'))
            || (t.starts_with('\'') && t.ends_with('\''))
        {
            t[1..t.len().saturating_sub(1)].to_string()
        } else {
            t.to_string()
        };
        out.push(unq);
    }
    Some(out)
}

fn parse_toml_val(raw: &str) -> Node {
    let t = raw.trim();
    if t.starts_with('[') && t.ends_with(']') {
        let inner = &t[1..t.len() - 1];
        let items = split_top_level(inner, ',')
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| parse_toml_val(&s))
            .collect();
        Node::Array(items)
    } else if t.starts_with('{') && t.ends_with('}') {
        let inner = &t[1..t.len() - 1];
        let mut entries = Vec::new();
        for pair in split_top_level(inner, ',') {
            if let Some(eq) = find_top_eq(&pair) {
                if let Some(kp) = parse_key_path(&pair[..eq]) {
                    let v = parse_toml_val(&pair[eq + 1..]);
                    let _ = set_path(&mut entries, &kp, v);
                }
            }
        }
        Node::Table(entries)
    } else {
        Node::Scalar(t.to_string())
    }
}

fn find_top_eq(s: &str) -> Option<usize> {
    let mut in_s = false;
    let mut in_d = false;
    let mut esc = false;
    for (i, ch) in s.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match ch {
            '\\' if in_d => esc = true,
            '"' if !in_s => in_d = !in_d,
            '\'' if !in_d => in_s = !in_s,
            '=' if !in_s && !in_d => return Some(i),
            _ => {}
        }
    }
    None
}

fn bracket_balance(s: &str) -> i32 {
    let mut bal = 0i32;
    let mut in_s = false;
    let mut in_d = false;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' && in_d {
            esc = true;
            continue;
        }
        if ch == '"' && !in_s {
            in_d = !in_d;
            continue;
        }
        if ch == '\'' && !in_d {
            in_s = !in_s;
            continue;
        }
        if !in_s && !in_d {
            match ch {
                '[' | '{' => bal += 1,
                ']' | '}' => bal -= 1,
                _ => {}
            }
        }
    }
    bal
}

pub fn parse_toml(src: &str) -> Option<Node> {
    let mut root: Vec<(String, Node)> = Vec::new();
    let mut cur_section: Vec<String> = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let stripped = strip_toml_comment(lines[i]).trim();
        i += 1;
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            let path = parse_key_path(&stripped[2..stripped.len() - 2])?;
            push_array_table(&mut root, &path)?;
            cur_section = path;
        } else if stripped.starts_with('[') && stripped.ends_with(']') {
            let path = parse_key_path(&stripped[1..stripped.len() - 1])?;
            // Ensure the section exists without dropping children that a
            // sub-table header already created under it.
            let _ = ensure_table_path(&mut root, &path);
            cur_section = path;
        } else {
            let eq = find_top_eq(stripped)?;
            let key_part = parse_key_path(&stripped[..eq])?;
            let mut val_buf = stripped[eq + 1..].trim().to_string();
            // Join multiline arrays / inline tables
            while bracket_balance(&val_buf) > 0 && i < lines.len() {
                let next = strip_toml_comment(lines[i]).trim();
                i += 1;
                if !next.is_empty() {
                    val_buf.push(' ');
                    val_buf.push_str(next);
                }
            }
            // Join triple-quoted multiline strings
            if (val_buf.starts_with("\"\"\"") && !val_buf[3..].contains("\"\"\""))
                || (val_buf.starts_with("'''") && !val_buf[3..].contains("'''"))
            {
                let delim = &val_buf[..3].to_string();
                while i < lines.len() {
                    let nl = lines[i];
                    i += 1;
                    val_buf.push('\n');
                    val_buf.push_str(nl);
                    if nl.contains(delim.as_str()) {
                        break;
                    }
                }
            }
            let mut full_path = cur_section.clone();
            full_path.extend(key_part);
            set_path(&mut root, &full_path, parse_toml_val(&val_buf))?;
        }
    }
    Some(Node::Table(root))
}

fn format_node(node: &Node, indent: usize, out: &mut String) {
    match node {
        Node::Scalar(s) => out.push_str(s),
        Node::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
            } else {
                out.push_str("[\n");
                for item in items {
                    for _ in 0..indent + 2 {
                        out.push(' ');
                    }
                    format_node(item, indent + 2, out);
                    out.push('\n');
                }
                for _ in 0..indent {
                    out.push(' ');
                }
                out.push(']');
            }
        }
        Node::Table(entries) => {
            let mut sorted: BTreeMap<&str, &Node> = BTreeMap::new();
            for (k, v) in entries {
                sorted.insert(k.as_str(), v);
            }
            if sorted.is_empty() {
                out.push_str("{}");
                return;
            }
            for (k, v) in sorted {
                for _ in 0..indent {
                    out.push(' ');
                }
                out.push_str(k);
                match v {
                    Node::Table(sub) if !sub.is_empty() => {
                        out.push_str(":\n");
                        format_node(v, indent + 2, out);
                    }
                    _ => {
                        out.push_str(": ");
                        format_node(v, indent, out);
                        out.push('\n');
                    }
                }
            }
        }
    }
}

fn count_reordered_nodes(a: &Node, b: &Node) -> usize {
    match (a, b) {
        (Node::Table(ea), Node::Table(eb)) => {
            let mut map_b: BTreeMap<&str, &Node> = BTreeMap::new();
            for (k, v) in eb {
                map_b.insert(k.as_str(), v);
            }
            let ca: Vec<&str> = ea
                .iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| map_b.contains_key(k))
                .collect();
            let cb: Vec<&str> = eb
                .iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| ea.iter().any(|(ka, _)| ka == k))
                .collect();
            let mut reordered = 0usize;
            for (i, k) in ca.iter().enumerate() {
                if cb.get(i) != Some(k) {
                    reordered += 1;
                }
            }
            for (k, va) in ea {
                if let Some(&vb) = map_b.get(k.as_str()) {
                    reordered += count_reordered_nodes(va, vb);
                }
            }
            reordered
        }
        (Node::Array(aa), Node::Array(ab)) => aa
            .iter()
            .zip(ab.iter())
            .map(|(x, y)| count_reordered_nodes(x, y))
            .sum(),
        _ => 0,
    }
}

pub fn project_toml(left_src: &str, right_src: &str) -> Option<(String, String, String, usize)> {
    let l_empty = left_src.trim().is_empty();
    let r_empty = right_src.trim().is_empty();
    if l_empty && r_empty {
        return None;
    }
    let lv = if l_empty { None } else { Some(parse_toml(left_src)?) };
    let rv = if r_empty { None } else { Some(parse_toml(right_src)?) };
    let reordered = match (&lv, &rv) {
        (Some(a), Some(b)) => count_reordered_nodes(a, b),
        _ => 0,
    };
    let mut left_out = String::new();
    let mut right_out = String::new();
    if let Some(ref a) = lv {
        format_node(a, 0, &mut left_out);
    }
    if let Some(ref b) = rv {
        format_node(b, 0, &mut right_out);
    }
    let summary = if reordered > 0 {
        format!("toml · {reordered} reordered keys hidden")
    } else {
        "toml · canonical sorted".to_string()
    };
    Some((left_out, right_out, summary, reordered))
}

// ============================================================================
// Common-Subset YAML Parser (bails cleanly to raw on anchors/aliases/tags)
// ============================================================================

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_s = false;
    let mut in_d = false;
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' if !in_d => in_s = !in_s,
            b'"' if !in_s => in_d = !in_d,
            b'#' if !in_s && !in_d && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &line[..i];
            }
            _ => {}
        }
    }
    line
}

fn yaml_has_unsupported_syntax(trimmed: &str) -> bool {
    if trimmed.starts_with("<<:") || trimmed.starts_with('!') || trimmed.starts_with('&') || trimmed.starts_with('*') {
        return true;
    }
    // Check value-side anchors/aliases/custom tags outside quotes
    if let Some(idx) = trimmed.find(": ") {
        let v = trimmed[idx + 2..].trim();
        if v.starts_with('&') || v.starts_with('*') || v.starts_with('!') {
            return true;
        }
    }
    false
}

fn find_yaml_colon(s: &str) -> Option<usize> {
    let mut in_s = false;
    let mut in_d = false;
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' if !in_d => in_s = !in_s,
            b'"' if !in_s => in_d = !in_d,
            b':' if !in_s
                && !in_d
                && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) =>
            {
                return Some(i);
            }
            _ => {}
        }
    }
    None
}

fn parse_yaml_block(lines: &[(usize, &str)], pos: &mut usize, min_indent: usize) -> Option<Node> {
    if *pos >= lines.len() {
        return Some(Node::Scalar(String::new()));
    }
    let (base_indent, first_txt) = lines[*pos];
    if base_indent < min_indent {
        return Some(Node::Scalar(String::new()));
    }
    if first_txt == "-" || first_txt.starts_with("- ") {
        let mut items = Vec::new();
        while *pos < lines.len() {
            let (ind, txt) = lines[*pos];
            if ind < base_indent {
                break;
            }
            if ind > base_indent || !(txt == "-" || txt.starts_with("- ")) {
                return None;
            }
            *pos += 1;
            let rest = txt.strip_prefix('-').unwrap_or("").trim();
            if rest.is_empty() {
                items.push(parse_yaml_block(lines, pos, base_indent + 1)?);
            } else if let Some(c) = find_yaml_colon(rest) {
                // Inline mapping inside sequence item (`- key: val`)
                let k = rest[..c].trim().to_string();
                let v_str = rest[c + 1..].trim();
                let mut tbl = Vec::new();
                let v = if v_str.is_empty() {
                    parse_yaml_block(lines, pos, base_indent + 2)?
                } else {
                    Node::Scalar(v_str.to_string())
                };
                tbl.push((k, v));
                // Collect sibling keys indented under this item
                if *pos < lines.len() && lines[*pos].0 > base_indent {
                    if let Node::Table(extra) = parse_yaml_block(lines, pos, base_indent + 1)? {
                        tbl.extend(extra);
                    }
                }
                items.push(Node::Table(tbl));
            } else {
                items.push(Node::Scalar(rest.to_string()));
            }
        }
        return Some(Node::Array(items));
    }

    // Mapping block
    let mut entries = Vec::new();
    while *pos < lines.len() {
        let (ind, txt) = lines[*pos];
        if ind < base_indent {
            break;
        }
        if ind != base_indent {
            return None;
        }
        let c = find_yaml_colon(txt)?;
        let key = txt[..c].trim().to_string();
        let val_part = txt[c + 1..].trim();
        *pos += 1;
        let val = if val_part.is_empty() {
            if *pos < lines.len() && lines[*pos].0 > base_indent {
                parse_yaml_block(lines, pos, base_indent + 1)?
            } else {
                Node::Scalar("null".to_string())
            }
        } else if matches!(val_part, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
            let mut block = String::from(val_part);
            while *pos < lines.len() && lines[*pos].0 > base_indent {
                block.push('\n');
                block.push_str(lines[*pos].1);
                *pos += 1;
            }
            Node::Scalar(block)
        } else {
            Node::Scalar(val_part.to_string())
        };
        entries.push((key, val));
    }
    Some(Node::Table(entries))
}

pub fn parse_yaml(src: &str) -> Option<Node> {
    let mut clean: Vec<(usize, &str)> = Vec::new();
    for raw in src.lines() {
        let no_c = strip_yaml_comment(raw);
        let trimmed = no_c.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        if yaml_has_unsupported_syntax(trimmed) {
            return None;
        }
        let indent = no_c.bytes().take_while(|&b| b == b' ').count();
        clean.push((indent, trimmed));
    }
    if clean.is_empty() {
        return Some(Node::Table(Vec::new()));
    }
    let mut pos = 0usize;
    let node = parse_yaml_block(&clean, &mut pos, 0)?;
    (pos == clean.len()).then_some(node)
}

pub fn project_yaml(left_src: &str, right_src: &str) -> Option<(String, String, String, usize)> {
    let l_empty = left_src.trim().is_empty();
    let r_empty = right_src.trim().is_empty();
    if l_empty && r_empty {
        return None;
    }
    let lv = if l_empty { None } else { Some(parse_yaml(left_src)?) };
    let rv = if r_empty { None } else { Some(parse_yaml(right_src)?) };
    let reordered = match (&lv, &rv) {
        (Some(a), Some(b)) => count_reordered_nodes(a, b),
        _ => 0,
    };
    let mut left_out = String::new();
    let mut right_out = String::new();
    if let Some(ref a) = lv {
        format_node(a, 0, &mut left_out);
    }
    if let Some(ref b) = rv {
        format_node(b, 0, &mut right_out);
    }
    let summary = if reordered > 0 {
        format!("yaml · {reordered} reordered keys hidden")
    } else {
        "yaml · canonical sorted".to_string()
    };
    Some((left_out, right_out, summary, reordered))
}
