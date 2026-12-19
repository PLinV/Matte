//! Search: the search bar above the categories finds a row on any page,
//! by its name, value, description or the page it is on, and OK on a
//! result opens that page with focus on the row.
//!
//! The pages searched are every category's own and the pages of settings
//! their rows open (Display > Advanced, a device's settings, System >
//! Diagnostics and its pages...);
//! lists to pick from (time zones, names, VPN fields) aren't.

use super::*;

/// Where a result is: its category, the rows opening the pages to it, and
/// the row there.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    cat: usize,
    path: Vec<RowId>,
    row: usize,
    id: RowId,
}

#[derive(Default)]
pub struct Search {
    /// What was typed (empty: nothing yet).
    pub query: String,
    /// The results as last looked for, each where it is.
    rows: Vec<SettingRow>,
    hits: Vec<Hit>,
}

/// Lowercase letters and digits only: "Wi-Fi" is found as "wifi".
fn fold(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Every word of `query` is in `text` (both folded).
fn matches(words: &[String], text: &str) -> bool {
    words.iter().all(|w| text.contains(w.as_str()))
}

/// A row that opens a page of settings worth searching.
fn opens_page(id: &RowId) -> bool {
    matches!(
        id,
        RowId::DisplayAdvanced
            | RowId::AudioDevice(_)
            | RowId::BtDevice(_)
            | RowId::System(
                SystemPage::Advanced
                    | SystemPage::Updates
                    | SystemPage::Diagnostics
                    | SystemPage::Diag(_)
            )
    )
}

/// How many pages deep search goes (System > Diagnostics > Display >
/// Resolutions).
const MAX_DEPTH: usize = 3;

impl Settings {
    /// Title, rows and actions of the results page.
    pub(super) fn search_rows(&self) -> (String, Vec<SettingRow>, Vec<RowId>) {
        let ids = vec![RowId::Info; self.search.rows.len()];
        ("Search".into(), self.search.rows.clone(), ids)
    }

    /// What the results page says when it has none.
    pub(super) fn search_empty(&self) -> String {
        if self.search.query.is_empty() {
            "Find a setting by its name or what it does.".into()
        } else {
            format!("Nothing matches “{}”.", self.search.query)
        }
    }

    /// OK on the search bar: the keyboard, with what was looked for.
    pub(super) fn ask_search(&mut self) {
        let request = TextRequest {
            title: "Search settings".into(),
            subtitle: "A setting's name, or what it does".into(),
            initial: self.search.query.clone(),
            max_len: 60,
            done_label: "Search".into(),
            ..Default::default()
        };
        self.ask_text(request, TextFor::Search);
    }

    /// The keyboard closed on `text`: the results, focus on the first.
    pub(super) fn search_typed(&mut self, text: String) {
        self.search.query = text.trim().to_string();
        self.nav.settings_cat = CAT_SEARCH;
        self.nav.settings_row = 0;
        self.refresh_search();
        self.nav.settings_in_detail = !self.search.rows.is_empty();
    }

    /// Look again (values change, devices come and go), while the results
    /// are on screen.
    pub(super) fn refresh_search(&mut self) {
        if self.nav.settings_cat != CAT_SEARCH || self.setup.is_some() {
            return;
        }
        let words: Vec<String> = self
            .search
            .query
            .split_whitespace()
            .map(fold)
            .filter(|w| !w.is_empty())
            .collect();
        let (mut rows, mut hits) = (Vec::new(), Vec::new());
        if !words.is_empty() {
            for cat in 0..CAT_COUNT {
                self.search_tree(&words, cat, &mut vec![], &mut vec![], &mut rows, &mut hits);
            }
        }
        self.search.rows = rows;
        self.search.hits = hits;
    }

    /// The page `path` leads to in category `cat`, and the pages its rows
    /// open, down to `MAX_DEPTH`.
    fn search_tree(
        &mut self,
        words: &[String],
        cat: usize,
        path: &mut Vec<RowId>,
        trail: &mut Vec<String>,
        rows: &mut Vec<SettingRow>,
        hits: &mut Vec<Hit>,
    ) {
        let (title, page, ids) = self.page_at(cat, path);
        trail.push(title);
        let names: Vec<&str> = trail.iter().map(String::as_str).collect();
        self.search_page(words, cat, path, &names, &page, &ids, rows, hits);
        if path.len() < MAX_DEPTH {
            for opener in ids.into_iter().filter(opens_page) {
                path.push(opener);
                self.search_tree(words, cat, path, trail, rows, hits);
                path.pop();
            }
        }
        trail.pop();
    }

    /// The rows of page `trail` that match, under a header naming it.
    #[allow(clippy::too_many_arguments)]
    fn search_page(
        &self,
        words: &[String],
        cat: usize,
        path: &[RowId],
        trail: &[&str],
        page: &[SettingRow],
        ids: &[RowId],
        rows: &mut Vec<SettingRow>,
        hits: &mut Vec<Hit>,
    ) {
        let place = trail.join(" · ");
        let folded_place = fold(&place);
        let mut section = String::new();
        let mut first = true;
        for (i, (r, id)) in page.iter().zip(ids).enumerate() {
            if !r.header.is_empty() {
                section = r.header.to_string();
            }
            // Nothing to find on these: setup's own rows.
            if *id == RowId::SetupNext {
                continue;
            }
            let text = fold(&format!(
                "{} {} {} {section} {folded_place}",
                r.label, r.value, r.description
            ));
            if !matches(words, &text) {
                continue;
            }
            let mut row = r.clone();
            row.header = if first {
                place.to_uppercase().into()
            } else {
                SharedString::new()
            };
            first = false;
            // OK goes to it: a switch or an action is used there.
            if r.kind == kind::SWITCH {
                row.value = if r.on { "On" } else { "Off" }.into();
            }
            if r.kind != kind::INFO {
                row.kind = kind::NAV;
            }
            rows.push(row);
            hits.push(Hit {
                cat,
                path: path.to_vec(),
                row: i,
                id: id.clone(),
            });
        }
    }

    /// Title, rows and actions of category `cat`'s page `path` leads to,
    /// as it would be on screen, without opening it.
    fn page_at(&mut self, cat: usize, path: &[RowId]) -> (String, Vec<SettingRow>, Vec<RowId>) {
        let saved = (
            self.nav.clone(),
            self.audio_page.take(),
            self.bt_page.take(),
            std::mem::take(&mut self.system_pages),
            std::mem::take(&mut self.disabled_page),
        );
        self.nav.settings_cat = cat;
        self.nav.settings_sub = vec![0; path.len()];
        for id in path {
            match id {
                RowId::AudioDevice(d) => self.audio_page = Some(d.clone()),
                RowId::BtDevice(a) => self.bt_page = Some(BtPage::Device(a.clone())),
                RowId::System(p) => self.system_pages.push(p.clone()),
                _ => {}
            }
        }
        // Apps' and VPNs' pages aren't searched: their state is elsewhere.
        let app_page = self.app_page.take();
        let vpn_pages = std::mem::take(&mut self.vpn.pages);
        let page = self.build_rows(cat);
        self.app_page = app_page;
        self.vpn.pages = vpn_pages;
        (
            self.nav,
            self.audio_page,
            self.bt_page,
            self.system_pages,
            self.disabled_page,
        ) = saved;
        page
    }

    /// OK on result `row`: its page, focus on it.
    pub(super) fn open_search_result(&mut self, row: usize) {
        let Some(hit) = self.search.hits.get(row).cloned() else {
            return;
        };
        self.nav.open_settings(hit.cat);
        self.audio_page = None;
        self.bt_page = None;
        self.system_pages.clear();
        self.disabled_page = false;
        self.app_page = None;
        self.vpn.reset();
        // The rows that open the pages to it, as if pressed.
        for step in &hit.path {
            let ids = self.build_rows(hit.cat).2;
            let Some(i) = ids.iter().position(|id| id == step) else {
                // Gone since (a device unplugged): its category.
                return;
            };
            self.nav.settings_row = i;
            self.rows = ids;
            self.activate_row(i);
        }
        let ids = self.build_rows(hit.cat).2;
        self.nav.settings_row = if ids.get(hit.row) == Some(&hit.id) {
            hit.row
        } else {
            ids.iter().position(|id| *id == hit.id).unwrap_or(0)
        };
        self.rows = ids;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_finds_words_however_written() {
        assert_eq!(fold("Wi-Fi"), "wifi");
        let words: Vec<String> = "wifi PASS".split_whitespace().map(fold).collect();
        assert!(matches(&words, &fold("Wi-Fi password")));
        assert!(!matches(&words, &fold("Wi-Fi")));
    }
}
