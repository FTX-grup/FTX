/// Shared Windows device-name grammar. Callers determine how to extract a
/// filename stem; display names and filesystem components have different rules.
pub(crate) fn reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_grammar_does_not_change_callers_stem_policy() {
        for stem in ["CON", "coNout$", "lpt0", "COM³"] {
            assert!(reserved_stem(stem));
        }
        for stem in ["CON ", "CON.jar", "com10", "completely", "safe"] {
            assert!(!reserved_stem(stem));
        }
    }
}
