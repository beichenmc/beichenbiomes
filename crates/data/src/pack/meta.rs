//! `pack.mcmeta` metadata, format compatibility, overlays, and resource filters.

use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// A `(major, minor)` Minecraft data pack format version (e.g. `129.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackFormatVersion {
    pub major: u32,
    pub minor: u32,
}

impl PackFormatVersion {
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Parse `"129.0"` or `"129"` (matching [`crate::PACK_VERSION_DATA`]).
    pub fn parse_str(s: &str) -> Self {
        let s = s.trim();
        if let Some((maj, min)) = s.split_once('.') {
            Self {
                major: maj.parse().unwrap_or(0),
                minor: min.parse().unwrap_or(0),
            }
        } else {
            Self { major: s.parse().unwrap_or(0), minor: 0 }
        }
    }

    /// Current server data pack format version from [`crate::PACK_VERSION_DATA`].
    pub fn current_data() -> Self {
        Self::parse_str(crate::PACK_VERSION_DATA)
    }
}

/// One conditional overlay entry declared in `pack.mcmeta` `overlays.entries`.
#[derive(Debug, Clone)]
pub struct PackOverlay {
    /// Safe relative directory name inside the pack root (e.g. `"overlay_26"`).
    pub directory: String,
    pub min_format: PackFormatVersion,
    pub max_format: PackFormatVersion,
}

impl PackOverlay {
    pub fn matches(&self, target: PackFormatVersion) -> bool {
        target >= self.min_format && target <= self.max_format
    }
}

/// One compiled `filter.block` entry from `pack.mcmeta`.
#[derive(Debug, Clone)]
pub struct PackFilterPattern {
    pub namespace: Option<Regex>,
    pub path: Option<Regex>,
}

impl PackFilterPattern {
    /// Whether `(namespace, rel_path)` (where `rel_path` is relative to
    /// `data/<ns>/`, e.g. `"loot_table/blocks/stone.json"`) is blocked by this
    /// rule. Uses unanchored substring matching, matching `Pattern.asPredicate`.
    pub fn matches(&self, namespace: &str, rel_path: &str) -> bool {
        let ns_ok = self
            .namespace
            .as_ref()
            .is_none_or(|re| re.is_match(namespace));
        let path_ok = self.path.as_ref().is_none_or(|re| re.is_match(rel_path));
        ns_ok && path_ok
    }
}

/// Parsed `pack.mcmeta` metadata for a datapack.
#[derive(Debug, Clone, Default)]
pub struct PackMeta {
    pub description: String,
    pub min_format: Option<PackFormatVersion>,
    pub max_format: Option<PackFormatVersion>,
    pub overlays: Vec<PackOverlay>,
    pub filters: Vec<PackFilterPattern>,
}

/// Maximum compiled regex memory per `filter.block` pattern (64 KiB).
const FILTER_REGEX_SIZE_LIMIT: usize = 64 * 1024;

impl PackMeta {
    /// Parse a `pack.mcmeta` UTF-8 JSON document (stripping any UTF-8 BOM).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let root: Value =
            serde_json::from_str(text).map_err(|e| format!("invalid pack.mcmeta JSON: {e}"))?;
        let pack = root
            .get("pack")
            .and_then(Value::as_object)
            .ok_or("pack.mcmeta missing `pack` object")?;

        let description = match pack.get("description") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(map)) => map
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        };

        let (min_format, max_format) = parse_format_range(pack)?;

        let mut overlays = Vec::new();
        if let Some(entries) = root
            .get("overlays")
            .and_then(|o| o.get("entries"))
            .and_then(Value::as_array)
        {
            for entry in entries {
                let Some(obj) = entry.as_object() else {
                    return Err("pack.mcmeta overlay entry must be an object".to_string());
                };
                let Some(dir) = obj.get("directory").and_then(Value::as_str) else {
                    return Err("pack.mcmeta overlay entry missing string `directory`".to_string());
                };
                if !is_safe_overlay_dir(dir) {
                    tracing::warn!("pack.mcmeta: ignoring unsafe overlay directory `{dir}`");
                    continue;
                }
                let (min_format, max_format) = parse_overlay_range(obj)?;
                overlays.push(PackOverlay {
                    directory: dir.to_string(),
                    min_format,
                    max_format,
                });
            }
        }

        let mut filters = Vec::new();
        if let Some(blocks) = root
            .get("filter")
            .and_then(|f| f.get("block"))
            .and_then(Value::as_array)
        {
            for block in blocks {
                let Some(obj) = block.as_object() else {
                    return Err("pack.mcmeta filter.block entry must be an object".to_string());
                };
                let ns_re = match obj.get("namespace") {
                    Some(Value::String(pat)) => Some(compile_filter_regex(pat).map_err(|e| {
                        format!("pack.mcmeta invalid filter namespace regex `{pat}`: {e}")
                    })?),
                    Some(_) => {
                        return Err("pack.mcmeta filter.block `namespace` must be a string".to_string());
                    }
                    None => None,
                };
                let path_re = match obj.get("path") {
                    Some(Value::String(pat)) => Some(compile_filter_regex(pat).map_err(|e| {
                        format!("pack.mcmeta invalid filter path regex `{pat}`: {e}")
                    })?),
                    Some(_) => {
                        return Err("pack.mcmeta filter.block `path` must be a string".to_string());
                    }
                    None => None,
                };
                if ns_re.is_some() || path_re.is_some() {
                    filters.push(PackFilterPattern {
                        namespace: ns_re,
                        path: path_re,
                    });
                }
            }
        }

        Ok(Self {
            description,
            min_format,
            max_format,
            overlays,
            filters,
        })
    }

    /// Whether `target` falls within the pack's declared format range (or true
    /// when no format bounds were specified).
    pub fn is_compatible(&self, target: PackFormatVersion) -> bool {
        let min_ok = self.min_format.is_none_or(|min| target >= min);
        let max_ok = self.max_format.is_none_or(|max| target <= max);
        min_ok && max_ok
    }

    /// Overlay directories active for `target`, in declared order.
    pub fn active_overlays(&self, target: PackFormatVersion) -> Vec<&str> {
        self.overlays
            .iter()
            .filter(|o| o.matches(target))
            .map(|o| o.directory.as_str())
            .collect()
    }

    /// Whether any `filter.block` rule in this pack blocks `(namespace, rel_path)`.
    pub fn blocks(&self, namespace: &str, rel_path: &str) -> bool {
        self.filters.iter().any(|f| f.matches(namespace, rel_path))
    }
}

fn compile_filter_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .size_limit(FILTER_REGEX_SIZE_LIMIT)
        .dfa_size_limit(FILTER_REGEX_SIZE_LIMIT)
        .build()
}

fn is_safe_overlay_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir != "."
        && dir != ".."
        && !dir.contains('/')
        && !dir.contains('\\')
        && !dir.contains(':')
        && !dir.bytes().any(|b| b == 0)
}

fn parse_version_value(
    v: &Value,
    default_minor: u32,
    field: &str,
) -> Result<PackFormatVersion, String> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .and_then(|u| u32::try_from(u).ok())
            .map(|major| PackFormatVersion::new(major, default_minor))
            .ok_or_else(|| format!("pack.mcmeta `{field}` must be a non-negative integer")),
        Value::Array(arr) if !arr.is_empty() && arr.len() <= 2 => {
            let major = arr[0]
                .as_u64()
                .and_then(|u| u32::try_from(u).ok())
                .ok_or_else(|| format!("pack.mcmeta `{field}[0]` must be a non-negative integer"))?;
            let minor = match arr.get(1) {
                Some(m) => m
                    .as_u64()
                    .and_then(|u| u32::try_from(u).ok())
                    .ok_or_else(|| format!("pack.mcmeta `{field}[1]` must be a non-negative integer"))?,
                None => default_minor,
            };
            Ok(PackFormatVersion::new(major, minor))
        }
        _ => Err(format!(
            "pack.mcmeta `{field}` must be an integer or [major, minor] array"
        )),
    }
}

fn parse_inclusive_range(
    v: &Value,
    field: &str,
) -> Result<(Option<PackFormatVersion>, Option<PackFormatVersion>), String> {
    match v {
        Value::Number(_) => {
            let min = parse_version_value(v, 0, field)?;
            let max = parse_version_value(v, u32::MAX, field)?;
            Ok((Some(min), Some(max)))
        }
        Value::Array(arr) => {
            if arr.len() != 2 {
                return Err(format!(
                    "pack.mcmeta `{field}` array must have exactly 2 elements"
                ));
            }
            let min = parse_version_value(&arr[0], 0, field)?;
            let max = parse_version_value(&arr[1], u32::MAX, field)?;
            Ok((Some(min), Some(max)))
        }
        Value::Object(obj) => {
            let min = match obj.get("min_inclusive") {
                Some(x) => Some(parse_version_value(x, 0, "min_inclusive")?),
                None => None,
            };
            let max = match obj.get("max_inclusive") {
                Some(x) => Some(parse_version_value(x, u32::MAX, "max_inclusive")?),
                None => None,
            };
            if min.is_none() && max.is_none() {
                return Err(format!(
                    "pack.mcmeta `{field}` object must specify min_inclusive or max_inclusive"
                ));
            }
            Ok((min, max))
        }
        _ => Err(format!(
            "pack.mcmeta `{field}` must be an integer, [min, max], or {{min_inclusive, max_inclusive}}"
        )),
    }
}

fn parse_format_range(
    pack: &serde_json::Map<String, Value>,
) -> Result<(Option<PackFormatVersion>, Option<PackFormatVersion>), String> {
    if pack.contains_key("min_format") || pack.contains_key("max_format") {
        let min = match pack.get("min_format") {
            Some(v) => Some(parse_version_value(v, 0, "min_format")?),
            None => None,
        };
        let max = match pack.get("max_format") {
            Some(v) => Some(parse_version_value(v, u32::MAX, "max_format")?),
            None => None,
        };
        return Ok((min, max));
    }
    if let Some(sup) = pack.get("supported_formats") {
        return parse_inclusive_range(sup, "supported_formats");
    }
    if let Some(pf) = pack.get("pack_format") {
        return Ok((
            Some(parse_version_value(pf, 0, "pack_format")?),
            Some(parse_version_value(pf, u32::MAX, "pack_format")?),
        ));
    }
    Ok((None, None))
}

fn parse_overlay_range(
    entry: &serde_json::Map<String, Value>,
) -> Result<(PackFormatVersion, PackFormatVersion), String> {
    let default_min = PackFormatVersion::new(0, 0);
    let default_max = PackFormatVersion::new(u32::MAX, u32::MAX);
    if entry.contains_key("min_format") || entry.contains_key("max_format") {
        let min = match entry.get("min_format") {
            Some(v) => parse_version_value(v, 0, "overlays[].min_format")?,
            None => default_min,
        };
        let max = match entry.get("max_format") {
            Some(v) => parse_version_value(v, u32::MAX, "overlays[].max_format")?,
            None => default_max,
        };
        return Ok((min, max));
    }
    if let Some(formats) = entry.get("formats") {
        let (min, max) = parse_inclusive_range(formats, "overlays[].formats")?;
        return Ok((min.unwrap_or(default_min), max.unwrap_or(default_max)));
    }
    Ok((default_min, default_max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_26x_formats_overlays_and_filters() {
        let raw = r#"{
            "pack": {
                "description": {"text": "Custom Loot"},
                "min_format": [128, 0],
                "max_format": 130
            },
            "overlays": {
                "entries": [
                    { "directory": "ov_old", "formats": [48, 80] },
                    { "directory": "ov_new", "min_format": 120, "max_format": 135 },
                    { "directory": "../escape", "min_format": 1, "max_format": 200 }
                ]
            },
            "filter": {
                "block": [
                    { "namespace": "^minecraft$", "path": "^loot_table/blocks/dirt\\.json$" }
                ]
            }
        }"#;
        let meta = PackMeta::parse(raw).expect("parse pack.mcmeta");
        assert_eq!(meta.description, "Custom Loot");
        assert!(meta.is_compatible(PackFormatVersion::new(129, 0)));
        assert!(!meta.is_compatible(PackFormatVersion::new(127, 9)));
        assert_eq!(
            meta.active_overlays(PackFormatVersion::new(129, 0)),
            vec!["ov_new"]
        );
        assert!(meta.blocks("minecraft", "loot_table/blocks/dirt.json"));
        assert!(!meta.blocks("minecraft", "loot_table/blocks/stone.json"));
        assert!(!meta.blocks("custom", "loot_table/blocks/dirt.json"));
    }
}
