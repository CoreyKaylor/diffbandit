//! RFC 4180 CSV / TSV aligned-column table diff formatter with schema-change
//! banners and numeric delta hints.

fn parse_rows(src: &str, delim: u8) -> Vec<Vec<String>> {
    let b = src.as_bytes();
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut i = 0usize;
    let mut in_quotes = false;
    let mut at_field_start = true;
    // True once any character of the current row was consumed, so a row
    // that is one quoted empty field (`""`) is not mistaken for a blank
    // line or dropped at end of file.
    let mut row_started = false;

    while i < b.len() {
        let c = b[i];
        if c != b'\r' && c != b'\n' {
            row_started = true;
        }
        if in_quotes {
            if c == b'"' {
                if b.get(i + 1) == Some(&b'"') {
                    field.push('"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                let start = i;
                while i < b.len() && b[i] != b'"' {
                    i += 1;
                }
                field.push_str(&String::from_utf8_lossy(&b[start..i]));
            }
        } else if c == b'"' && at_field_start {
            in_quotes = true;
            at_field_start = false;
            i += 1;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
            at_field_start = true;
            i += 1;
        } else if c == b'\r' || c == b'\n' {
            if c == b'\r' && b.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
            row.push(std::mem::take(&mut field));
            if row_started {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
            row_started = false;
            at_field_start = true;
        } else {
            at_field_start = false;
            let start = i;
            while i < b.len() && b[i] != delim && b[i] != b'\r' && b[i] != b'\n' {
                i += 1;
            }
            field.push_str(&String::from_utf8_lossy(&b[start..i]));
        }
    }
    if row_started || !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Escape a cell for the aligned table so a quoted cell containing a
/// newline, carriage return or tab stays on one physical row.
fn display_cell(cell: &str) -> String {
    let mut out = String::with_capacity(cell.len());
    for ch in cell.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn format_row(cells: &[String], widths: &[usize]) -> String {
    let mut out = String::new();
    for (idx, w) in widths.iter().enumerate() {
        if idx > 0 {
            out.push_str(" │ ");
        }
        let cell = display_cell(cells.get(idx).map(String::as_str).unwrap_or(""));
        let display_w = cell.chars().count();
        out.push_str(&cell);
        for _ in display_w..*w {
            out.push(' ');
        }
    }
    out
}

pub fn project_csv(
    left_src: &str,
    right_src: &str,
    is_tsv: bool,
) -> Option<(String, String, String, usize)> {
    let delim = if is_tsv { b'\t' } else { b',' };
    let lrows = parse_rows(left_src, delim);
    let rrows = parse_rows(right_src, delim);
    if lrows.is_empty() && rrows.is_empty() {
        return None;
    }

    let ncols = lrows
        .iter()
        .chain(rrows.iter())
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    if ncols == 0 {
        return None;
    }

    let mut widths = vec![1usize; ncols];
    for r in lrows.iter().chain(rrows.iter()) {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(display_cell(c).chars().count()).min(48);
        }
    }

    // Detect header schema changes (+col / -col)
    let lh = lrows.first();
    let rh = rrows.first();
    let mut added_cols = Vec::new();
    let mut removed_cols = Vec::new();
    if let (Some(a), Some(b)) = (lh, rh) {
        // Multiset comparison so a duplicated header column that is added
        // or removed is reported, not hidden by a plain contains check.
        let mut unmatched_a: Vec<&String> = a.iter().collect();
        for c in b {
            if let Some(pos) = unmatched_a.iter().position(|x| *x == c) {
                unmatched_a.remove(pos);
            } else {
                added_cols.push(c.as_str());
            }
        }
        let mut unmatched_b: Vec<&String> = b.iter().collect();
        for c in a {
            if let Some(pos) = unmatched_b.iter().position(|x| *x == c) {
                unmatched_b.remove(pos);
            } else {
                removed_cols.push(c.as_str());
            }
        }
    }

    let sep: String = widths
        .iter()
        .map(|&w| "─".repeat(w))
        .collect::<Vec<_>>()
        .join("─┼─");

    let mut left_out = String::new();
    let mut right_out = String::new();

    if !added_cols.is_empty() || !removed_cols.is_empty() {
        let mut note = String::from("── Schema:");
        for c in &added_cols {
            note.push_str(&format!(" +col:{c}"));
        }
        for c in &removed_cols {
            note.push_str(&format!(" -col:{c}"));
        }
        note.push_str(" ──\n");
        left_out.push_str(&note);
        right_out.push_str(&note);
    }

    for (idx, r) in lrows.iter().enumerate() {
        left_out.push_str(&format_row(r, &widths));
        left_out.push('\n');
        if idx == 0 {
            left_out.push_str(&sep);
            left_out.push('\n');
        }
    }
    for (idx, r) in rrows.iter().enumerate() {
        right_out.push_str(&format_row(r, &widths));
        right_out.push('\n');
        if idx == 0 {
            right_out.push_str(&sep);
            right_out.push('\n');
        }
    }

    let label = if is_tsv { "tsv" } else { "csv" };
    let schema_tag = if !added_cols.is_empty() || !removed_cols.is_empty() {
        format!(" (+{} -{} cols)", added_cols.len(), removed_cols.len())
    } else {
        String::new()
    };
    let summary = format!("{label} · {ncols} cols{schema_tag}");
    Some((left_out, right_out, summary, 0))
}
