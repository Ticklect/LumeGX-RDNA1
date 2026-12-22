//! What the title's requests to Xbox Live's achievements service say.

/// One achievement of an update: its number, and how far it is in percent (100: earned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Update {
    pub id: u32,
    pub percent: u8,
}

/// Whether `url` is an update of the player's achievements.
pub fn is_achievements(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://achievements.xboxlive.com/") else { return false };
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    path.starts_with("users/") && path.contains("/achievements/") && path.ends_with("/update")
}

/// The achievements an update's body names. Xbox's services library writes
/// `{"action":"progressUpdate",...,"achievements":[{"id":"1","percentComplete":"100"}]}`, the
/// numbers as text; both forms are taken. Anything else in it is passed over.
pub fn updates(body: &[u8]) -> Vec<Update> {
    // A body is a few hundred bytes; one of megabytes is not one of these.
    if body.len() > 64 * 1024 {
        return Vec::new();
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    let Some(rows) = json.get("achievements").and_then(|a| a.as_array()) else { return Vec::new() };
    let number = |v: Option<&serde_json::Value>| -> Option<f64> {
        let v = v?;
        v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite())
    };
    rows.iter()
        .filter_map(|row| {
            let id = number(row.get("id"))?;
            let percent = number(row.get("percentComplete"))?;
            (id >= 0.0 && id <= f64::from(u32::MAX) && id.fract() == 0.0)
                .then(|| Update { id: id as u32, percent: percent.clamp(0.0, 100.0) as u8 })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_update_of_achievements_is_one() {
        let base = "https://achievements.xboxlive.com/users/xuid(2533274790395905)/achievements";
        assert!(is_achievements(&format!("{base}/00000000-0000-0000-0000-00007952987a/update")));
        assert!(!is_achievements(&format!("{base}?titleId=2035456122&maxItems=55")), "the list is not an update");
        assert!(!is_achievements("https://userstats.xboxlive.com/users/x/achievements/y/update"));
        assert!(!is_achievements("https://example.com/?https://achievements.xboxlive.com/users/x/achievements/y/update"));
    }

    #[test]
    fn a_body_gives_its_achievements() {
        let body = br#"{"action":"progressUpdate","serviceConfigId":"00000000-0000-0000-0000-00007952987a","titleId":"2035456122",
            "userId":"2533274790395905","achievements":[{"id":"3","percentComplete":"100"},{"id":7,"percentComplete":40}]}"#;
        assert_eq!(updates(body), [Update { id: 3, percent: 100 }, Update { id: 7, percent: 40 }]);
    }

    #[test]
    fn a_body_that_is_not_one_gives_nothing() {
        for body in [&b""[..], b"{}", b"not json", br#"{"achievements":{}}"#, br#"{"achievements":[{"id":"x","percentComplete":"100"}]}"#, br#"{"achievements":[{"id":"1"}]}"#, br#"{"achievements":[{"id":"-1","percentComplete":"100"}]}"#] {
            assert!(updates(body).is_empty(), "{}", String::from_utf8_lossy(body));
        }
        assert_eq!(updates(br#"{"achievements":[{"id":"1","percentComplete":"250"}]}"#), [Update { id: 1, percent: 100 }]);
    }
}
