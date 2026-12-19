//! Focus and navigation in Settings: a pure state machine, as the shell's
//! (the views only render it).

use matte_app::step;
use matte_app::Action;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Categories on the left, the open one's rows on the right.
    Settings,
    /// One setting's options, each with what it does.
    Choice,
}

/// Settings categories, in the order of the navigation list (decision
/// 0019, Apps added by 0022).
pub const CAT_NETWORK: usize = 0;
pub const CAT_DISPLAY: usize = 1;
pub const CAT_SOUND: usize = 2;
/// Remotes & devices: Bluetooth pairing, the input devices read and the
/// keyboard layout.
pub const CAT_DEVICES: usize = 3;
pub const CAT_ACCESSIBILITY: usize = 4;
/// Every app, and where it comes from.
pub const CAT_APPS: usize = 5;
/// How much is free, the apps by size and the drives plugged in.
pub const CAT_STORAGE: usize = 6;
/// About, clock, power, and the pages hardly anyone opens (Advanced,
/// Diagnostics).
pub const CAT_SYSTEM: usize = 7;
pub const CAT_COUNT: usize = 8;
/// The search bar above the categories: its results in the detail pane
/// (`settings_cat` past the categories, none of them current).
pub const CAT_SEARCH: usize = CAT_COUNT;

/// Sizes of the lists the focus moves through.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Counts {
    /// Focusable rows in the open category's detail pane.
    pub setting_rows: usize,
    /// Options on the Choice screen; `false` = unavailable (greyed out,
    /// focus skips it).
    pub choice_enabled: Vec<bool>,
}

/// Side effects requested by navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Moved,
    /// OK on settings row `row` of the open category.
    ActivateSetting {
        row: usize,
    },
    /// Back on a sub-page (an audio device's settings): the category's
    /// own rows are shown again.
    CloseSubPage,
    /// Option `i` chosen on the Choice screen.
    Choose(usize),
    /// Back from the categories: the viewer leaves Settings.
    Close,
    /// Back on a setup step's own rows: the step before (decision 0045).
    SetupBack,
    /// OK on the search bar: the keyboard, for what to look for.
    Search,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nav {
    pub screen: Screen,
    pub settings_cat: usize,
    pub settings_row: usize,
    pub settings_in_detail: bool,
    /// Sub-pages open in the detail pane (an audio device's settings),
    /// innermost last, each with the row of the page below it that opened
    /// it.
    pub settings_sub: Vec<usize>,
    /// Focused option on the Choice screen.
    pub choice_focus: usize,
    /// Setup's steps are shown instead of the categories (decision 0045):
    /// focus stays in the rows, Back goes to the step before.
    pub setup: bool,
}

impl Default for Nav {
    fn default() -> Self {
        Self::new()
    }
}

impl Nav {
    pub fn new() -> Self {
        Self {
            screen: Screen::Settings,
            settings_cat: CAT_DISPLAY,
            settings_row: 0,
            settings_in_detail: false,
            settings_sub: Vec::new(),
            choice_focus: 0,
            setup: false,
        }
    }

    /// Open `category`, focus in its rows (`clamp` moves it to the
    /// category list if the category has none).
    pub fn open_settings(&mut self, category: usize) {
        self.screen = Screen::Settings;
        self.settings_cat = category.min(CAT_COUNT - 1);
        self.settings_row = 0;
        self.settings_sub.clear();
        self.settings_in_detail = true;
    }

    /// Show a setup step's own rows, on its first one.
    pub fn open_setup_step(&mut self, category: usize) {
        self.open_settings(category);
        self.setup = true;
    }

    /// Open a sub-page from the focused settings row; its rows are counted
    /// in `setting_rows` from now on.
    pub fn open_sub_page(&mut self) {
        self.settings_sub.push(self.settings_row);
        self.settings_row = 0;
    }

    /// How many sub-pages are open (0: the category's own rows).
    pub fn sub_depth(&self) -> usize {
        self.settings_sub.len()
    }

    /// Close the innermost sub-page, focus back on the row that opened it.
    pub fn close_sub_page(&mut self) {
        self.settings_row = self.settings_sub.pop().unwrap_or(0);
    }

    /// Open the Choice screen with focus on option `focus` (the current one).
    pub fn open_choice(&mut self, focus: usize) {
        self.choice_focus = focus;
        self.screen = Screen::Choice;
    }

    /// Keep focus valid after list sizes change (e.g. a network disappears).
    pub fn clamp(&mut self, c: &Counts) {
        self.settings_row = self.settings_row.min(c.setting_rows.saturating_sub(1));
        if self.settings_in_detail && c.setting_rows == 0 && !self.setup {
            self.settings_in_detail = false;
        }
    }

    pub fn handle(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        match self.screen {
            Screen::Settings => self.handle_settings(action, c),
            Screen::Choice => self.handle_choice(action, c),
        }
    }

    fn handle_choice(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        match action {
            Action::Up | Action::Down => {
                let d: i64 = if action == Action::Up { -1 } else { 1 };
                // Next available option in that direction; unavailable ones
                // are explained on screen but can't take focus.
                let mut i = self.choice_focus as i64 + d;
                while i >= 0 && (i as usize) < c.choice_enabled.len() {
                    if c.choice_enabled[i as usize] {
                        self.choice_focus = i as usize;
                        return vec![Effect::Moved];
                    }
                    i += d;
                }
                vec![]
            }
            Action::Ok if c.choice_enabled.get(self.choice_focus) == Some(&true) => {
                let i = self.choice_focus;
                self.screen = Screen::Settings;
                vec![Effect::Choose(i)]
            }
            Action::Back | Action::Left => {
                self.screen = Screen::Settings;
                vec![Effect::Moved]
            }
            _ => vec![],
        }
    }

    fn handle_settings(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        let moved = vec![Effect::Moved];
        if self.setup && self.settings_sub.is_empty() {
            match action {
                Action::Back => return vec![Effect::SetupBack],
                Action::Left => return vec![],
                _ => {}
            }
        }
        if !self.settings_in_detail {
            // The search bar first, then the categories.
            let at = |cat: usize| if cat == CAT_SEARCH { 0 } else { cat + 1 };
            return match action {
                Action::Up | Action::Down => {
                    let d = if action == Action::Up { -1 } else { 1 };
                    match step(at(self.settings_cat), CAT_COUNT + 1, d) {
                        Some(i) => {
                            self.settings_cat = if i == 0 { CAT_SEARCH } else { i - 1 };
                            self.settings_row = 0;
                            moved
                        }
                        None => vec![],
                    }
                }
                Action::Ok if self.settings_cat == CAT_SEARCH => vec![Effect::Search],
                Action::Right | Action::Ok if c.setting_rows > 0 => {
                    self.settings_in_detail = true;
                    self.settings_row = 0;
                    moved
                }
                Action::Back => vec![Effect::Close],
                _ => vec![],
            };
        }
        match action {
            Action::Up | Action::Down => {
                let d = if action == Action::Up { -1 } else { 1 };
                match step(self.settings_row, c.setting_rows, d) {
                    Some(i) => {
                        self.settings_row = i;
                        moved
                    }
                    None => vec![],
                }
            }
            Action::Left | Action::Back if !self.settings_sub.is_empty() => {
                self.close_sub_page();
                vec![Effect::CloseSubPage]
            }
            Action::Left | Action::Back => {
                self.settings_in_detail = false;
                moved
            }
            Action::Ok => vec![Effect::ActivateSetting {
                row: self.settings_row,
            }],
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> Counts {
        Counts {
            setting_rows: 5,
            choice_enabled: vec![true, false, true],
        }
    }

    #[test]
    fn back_from_the_categories_leaves_settings() {
        let c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_DISPLAY);
        assert!(n.settings_in_detail);
        n.handle(Action::Back, &c);
        assert!(!n.settings_in_detail);
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::Close]);
    }

    #[test]
    fn settings_category_without_rows_stays_in_nav() {
        let mut c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_NETWORK);
        assert!(n.settings_in_detail);
        n.handle(Action::Left, &c);
        n.handle(Action::Down, &c); // Display
        n.handle(Action::Down, &c); // Sound
        n.handle(Action::Down, &c); // Remotes & devices
        c.setting_rows = 0; // counted for the category now in focus
        assert!(n.handle(Action::Right, &c).is_empty());
        assert!(!n.settings_in_detail);
        // Opened straight on a category without rows: clamp hands focus to
        // the category list.
        n.open_settings(CAT_ACCESSIBILITY);
        n.clamp(&c);
        assert!(!n.settings_in_detail);
    }

    #[test]
    fn back_from_a_sub_page_returns_to_its_row() {
        let c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_SOUND);
        n.handle(Action::Down, &c);
        n.handle(Action::Down, &c);
        n.open_sub_page();
        assert_eq!((n.settings_row, n.sub_depth()), (0, 1));
        // A sub-page of the sub-page: Back closes one at a time.
        n.handle(Action::Down, &c);
        n.open_sub_page();
        assert_eq!(n.sub_depth(), 2);
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::CloseSubPage]);
        assert_eq!((n.settings_row, n.sub_depth()), (1, 1));
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::CloseSubPage]);
        assert_eq!(
            (n.settings_row, n.sub_depth(), n.settings_in_detail),
            (2, 0, true)
        );
        // A second Back leaves the detail pane as usual.
        n.handle(Action::Back, &c);
        assert!(!n.settings_in_detail);
    }

    #[test]
    fn settings_ok_activates_row() {
        let c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_DISPLAY);
        n.handle(Action::Down, &c);
        assert_eq!(
            n.handle(Action::Ok, &c),
            vec![Effect::ActivateSetting { row: 1 }]
        );
    }

    #[test]
    fn choice_screen_skips_unavailable_options() {
        let c = counts(); // options: available, unavailable, available
        let mut n = Nav::new();
        n.open_settings(CAT_DISPLAY);
        n.open_choice(0);
        assert_eq!(n.screen, Screen::Choice);
        n.handle(Action::Down, &c);
        assert_eq!(n.choice_focus, 2, "the unavailable option is skipped");
        assert!(n.handle(Action::Down, &c).is_empty());
        n.handle(Action::Up, &c);
        assert_eq!(n.choice_focus, 0);
        n.choice_focus = 1; // even if focus lands there somehow, OK does nothing
        assert!(n.handle(Action::Ok, &c).is_empty());
        n.choice_focus = 2;
        assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Choose(2)]);
        assert_eq!(n.screen, Screen::Settings, "choosing returns to Settings");
        n.open_choice(0);
        n.handle(Action::Back, &c);
        assert_eq!(n.screen, Screen::Settings);
    }

    #[test]
    fn setup_back_goes_a_step_back_after_its_pages() {
        let c = counts();
        let mut n = Nav::new();
        n.open_setup_step(CAT_SYSTEM);
        assert!(
            n.handle(Action::Left, &c).is_empty(),
            "no categories to go to"
        );
        assert!(n.settings_in_detail);
        n.handle(Action::Down, &c);
        n.open_sub_page();
        // A page opened from the step closes first.
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::CloseSubPage]);
        assert_eq!(n.settings_row, 1);
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::SetupBack]);
        // Never left for the categories, even without rows.
        n.clamp(&Counts::default());
        assert!(n.settings_in_detail);
    }

    #[test]
    fn the_search_bar_is_above_the_categories() {
        let mut c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_NETWORK);
        n.handle(Action::Left, &c);
        n.handle(Action::Up, &c);
        assert_eq!(n.settings_cat, CAT_SEARCH);
        assert!(n.handle(Action::Up, &c).is_empty(), "nothing above it");
        assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Search]);
        assert!(
            !n.settings_in_detail,
            "OK types, it doesn't enter the results"
        );
        // Right goes into the results, when there are some.
        n.handle(Action::Right, &c);
        assert!(n.settings_in_detail);
        n.handle(Action::Back, &c);
        assert_eq!((n.settings_cat, n.settings_in_detail), (CAT_SEARCH, false));
        c.setting_rows = 0;
        assert!(n.handle(Action::Right, &c).is_empty());
        n.handle(Action::Down, &c);
        assert_eq!(n.settings_cat, CAT_NETWORK);
        assert_eq!(n.handle(Action::Back, &c), vec![Effect::Close]);
    }

    #[test]
    fn clamp_after_rows_shrink() {
        let mut c = counts();
        let mut n = Nav::new();
        n.open_settings(CAT_NETWORK);
        n.settings_row = 4;
        c.setting_rows = 2;
        n.clamp(&c);
        assert_eq!(n.settings_row, 1);
    }
}
