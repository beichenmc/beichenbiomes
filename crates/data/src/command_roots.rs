//! Root literals of vanilla 26.3's command tree (`command_roots.txt`), loaded at runtime.

use std::collections::HashSet;
use std::sync::LazyLock;

static ROOTS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    crate::blob::store().command_roots.iter().copied().collect()
});

/// Whether `name` is a root literal of vanilla's command report (`commands.json` `children`).
pub fn is_vanilla_root(name: &str) -> bool {
    ROOTS.contains(name)
}

/// Every vanilla root literal, sorted as the report file lists them.
pub fn vanilla_roots() -> impl Iterator<Item = &'static str> {
    crate::blob::store().command_roots.iter().copied()
}
