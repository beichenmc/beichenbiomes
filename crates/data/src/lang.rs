//! Vanilla `en_us` translation table, loaded lazily on first lookup from `en_us.json`.

use std::collections::BTreeMap;
use std::fs;
use std::sync::OnceLock;

static LANG: OnceLock<Box<[(Box<str>, Box<str>)]>> = OnceLock::new();

fn load_lang() -> Box<[(Box<str>, Box<str>)]> {
    let dir = crate::runtime::resolve_data_dir()
        .unwrap_or_else(|e| panic!("failed to resolve vanilla-data dir for en_us.json: {e}"));
    let path = crate::runtime::resolve_data_file(&dir, "en_us.json")
        .unwrap_or_else(|e| panic!("failed to locate en_us.json: {e}"));
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    let map: BTreeMap<String, String> = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()));
    map.into_iter()
        .map(|(k, v)| (k.into_boxed_str(), v.into_boxed_str()))
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

/// The `en_us` template for a translation key (`%s`, `%1$s`, … placeholders
/// unexpanded), or `None` when vanilla has no such key.
pub fn en_us(key: &str) -> Option<&'static str> {
    let lang = LANG.get_or_init(load_lang);
    lang.binary_search_by(|(k, _)| k.as_ref().cmp(key))
        .ok()
        .map(|i| lang[i].1.as_ref())
}

#[cfg(test)]
mod tests {
    use super::en_us;

    #[test]
    fn looks_up_vanilla_templates() {
        assert_eq!(en_us("commands.give.success.single"), Some("Gave %s %s to %s"));
        assert_eq!(en_us("chat.square_brackets"), Some("[%s]"));
        assert_eq!(en_us("item.minecraft.diamond_sword"), Some("Diamond Sword"));
    }

    #[test]
    fn unknown_keys_are_none() {
        assert_eq!(en_us("no.such.key"), None);
        assert_eq!(en_us(""), None);
    }
}
