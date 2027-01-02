use std::path::{Path, PathBuf};

const DRAWER: &str = r#""$HOME/.config/genoa/waybar-drawer.jsonc""#;
const USER_MODULES: &str = r#""$HOME/.config/waybar/UserModules""#;
const LEGACY_GROUP: &str = r#""group/apps""#;
const DRAWER_GROUP: &str = r#""group/genoa-apps""#;

pub fn fragment_path(home: &Path) -> PathBuf {
    home.join(".config/genoa/waybar-drawer.jsonc")
}

pub fn defines_drawer(fragment: &str) -> bool {
    fragment.trim_end().ends_with('}')
        && fragment
            .trim_start()
            .strip_prefix('{')
            .and_then(|body| body.trim_start().strip_prefix(DRAWER_GROUP))
            .and_then(|key| key.trim_start().strip_prefix(':'))
            .is_some_and(|value| value.trim_start().starts_with('{'))
}

pub fn enable_drawer(source: &str) -> Option<String> {
    let group = [
        r#""modules-left""#,
        r#""modules-center""#,
        r#""modules-right""#,
    ]
    .into_iter()
    .find_map(|key| array_item(source, key, LEGACY_GROUP))?;
    let mut updated = source.to_owned();
    updated.replace_range(group..group + LEGACY_GROUP.len(), DRAWER_GROUP);
    if array_item(&updated, r#""include""#, DRAWER).is_none() {
        let anchor = array_item(&updated, r#""include""#, USER_MODULES)?;
        updated.insert_str(anchor, &format!("{DRAWER},\n      "));
    }
    Some(updated)
}

// Match complete items in the shipped flat arrays. A path in a comment,
// tooltip or command does not load a Waybar group.
fn array_item(source: &str, key: &str, item: &str) -> Option<usize> {
    let (before, after) = source.split_once(key)?;
    if before
        .lines()
        .next_back()
        .is_some_and(|line| line.contains("//"))
    {
        return None;
    }
    let array = after
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('[')?;
    let mut offset = source.len() - array.len();
    let (entries, _) = array.split_once(']')?;
    if entries.contains("/*") {
        return None;
    }
    for line in entries.split_inclusive('\n') {
        let code = line.split("//").next()?;
        for (pos, _) in code.match_indices(item) {
            let left = code[..pos].trim_end();
            let right = code[pos + item.len()..].trim_start();
            if (left.is_empty() || left.ends_with(','))
                && (right.is_empty() || right.starts_with(','))
            {
                return Some(offset + pos);
            }
        }
        offset += line.len();
    }
    None
}
