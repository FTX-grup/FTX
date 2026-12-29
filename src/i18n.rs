use std::collections::HashMap;
use std::sync::LazyLock;

static EN: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/en.json")).expect("valid English locale")
});
static RU: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/ru.json")).expect("valid Russian locale")
});

pub fn tr(lang: &str, key: &str) -> String {
    let dictionary = if lang == "en" { &*EN } else { &*RU };
    dictionary
        .get(key)
        .or_else(|| EN.get(key))
        .cloned()
        .unwrap_or_else(|| key.to_owned())
}

pub fn tr_with(lang: &str, key: &str, values: &[(&str, &str)]) -> String {
    let mut text = tr(lang, key);
    for (name, value) in values {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionaries_have_matching_and_nonempty_entries() {
        assert_eq!(EN.len(), RU.len());
        assert!(EN.keys().all(|key| RU.contains_key(key)));
        assert!(EN.values().chain(RU.values()).all(|text| !text.is_empty()));
        assert_eq!(tr("en", "download"), "Download");
        assert_ne!(tr("en", "download"), tr("ru", "download"));
    }

    #[test]
    fn unknown_keys_fall_back_without_panicking() {
        assert_eq!(tr("en", "not_available"), "not_available");
    }
}
