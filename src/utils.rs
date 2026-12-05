use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use chrono::{DateTime, TimeZone, Utc};

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

pub fn now_iso() -> String {
    now_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn iso_utc(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn parse_iso(value: Option<&str>) -> Option<DateTime<Utc>> {
    let value = value?;
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S %z")
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        })
}

pub fn filetime_to_iso(filetime: i64) -> Option<String> {
    if filetime <= 0 {
        return None;
    }
    let unix_100ns = filetime - 116_444_736_000_000_000;
    let secs = unix_100ns.div_euclid(10_000_000);
    let nanos = (unix_100ns.rem_euclid(10_000_000) * 100) as u32;
    Utc.timestamp_opt(secs, nanos)
        .single()
        .map(iso_utc)
}

pub fn current_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub fn sanitize_filename(name: &str, fallback: &str, max_len: usize) -> String {
    let name = name.replace('\\', "/");
    let base = name.rsplit('/').next().unwrap_or("");
    let mut clean: String = base
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    clean = clean.trim_matches([' ', '.']).to_string();
    if clean.is_empty() {
        clean = fallback.to_string();
    }
    if clean.len() > max_len {
        let path = Path::new(&clean);
        let suffix = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| format!(".{}", &ext[..ext.len().min(16)]))
            .unwrap_or_default();
        let stem_limit = max_len.saturating_sub(suffix.chars().count()).max(1);
        let stem = clean.trim_end_matches(&suffix);
        clean = format!("{}{}", take_chars(stem, stem_limit).trim_end_matches([' ', '.']), suffix);
    }
    let stem_upper = clean
        .split('.')
        .next()
        .unwrap_or(&clean)
        .to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem_upper.as_str()) {
        clean.insert(0, '_');
    }
    clean
}

pub fn take_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

pub fn safe_folder_parts(folder: &str, max_segments: usize) -> Vec<String> {
    let mut parts: Vec<String> = folder
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.trim().is_empty())
        .take(max_segments)
        .map(|part| sanitize_filename(part, "folder", 80))
        .collect();
    if parts.is_empty() {
        parts.push("Unfiled".to_string());
    }
    parts
}

pub fn slugify(value: &str, fallback: &str, max_len: usize) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in value.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
            last_dash = false;
        } else if ch.is_whitespace() || ch == '-' || ch == '_' {
            if !last_dash && !slug.is_empty() {
                slug.push('-');
                last_dash = true;
            }
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        return fallback.to_string();
    }
    let slug = take_chars(slug, max_len);
    slug.trim_end_matches('-').to_string()
}

pub fn path_within(path: &Path, root: &Path) -> bool {
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    path.starts_with(root)
}

pub fn canonical_regular_file(path: &Path) -> Result<PathBuf> {
    let canonical = path
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("file does not exist or is not readable"))?;
    if !canonical.is_file() {
        bail!("path is not a regular file");
    }
    Ok(canonical)
}

pub fn strip_illegal_xml_control(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '\u{0000}'..='\u{0008}' | '\u{000B}' | '\u{000C}' | '\u{000E}'..='\u{001F}'))
        .collect()
}

pub fn format_bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = value as f64;
    let mut idx = 0;
    while size >= 1024.0 && idx < UNITS.len() - 1 {
        size /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} {}", value, UNITS[idx])
    } else {
        format!("{:.1} {}", size, UNITS[idx])
    }
}

/// Returns a relative, slash-separated path, rejecting paths that escape the base.
pub fn relative_posix(path: &Path, base: &Path) -> Option<String> {
    let rel = pathdiff(path, base)?;
    let mut out = String::new();
    for comp in rel.components() {
        match comp {
            Component::ParentDir => {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str("..");
            }
            Component::Normal(value) => {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str(&value.to_string_lossy());
            }
            _ => {}
        }
    }
    Some(out)
}

fn pathdiff(path: &Path, base: &Path) -> Option<PathBuf> {
    // Lexical diff; unlike canonicalize this also works for a Markdown file
    // that is about to be written.
    let path_components: Vec<Component<'_>> = path.components().collect();
    let base_components: Vec<Component<'_>> = base.components().collect();
    let mut common = 0usize;
    while common < path_components.len()
        && common < base_components.len()
        && path_components[common] == base_components[common]
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..base_components.len() {
        rel.push("..");
    }
    for component in &path_components[common..] {
        rel.push(component.as_os_str());
    }
    Some(rel)
}

pub fn escape_markdown_link_label(label: &str) -> String {
    label.replace('[', "\\[").replace(']', "\\]")
}

pub fn truncate_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars).collect();
    out.push('…');
    out
}
