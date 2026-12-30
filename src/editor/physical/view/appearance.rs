//! Installed appearance tiles use the same bounds as Browser's preview layer.
use super::{ACCENT, Action, Command, INK, MUTED, Sheet, ui};
use crate::editor::browser::tile_bounds;

impl Sheet<'_, '_> {
    pub(super) fn appearance(&mut self) {
        let Some((ids, page)) = self.draft.browser_page(self.app) else {
            return;
        };
        let size = self.app.browser_page_size();
        let skins = self.draft.browsing_skins();
        let title = if skins {
            "Fitted skins".into()
        } else {
            format!("Material slot {}", self.draft.slot)
        };
        ui::text_px(self.v, &title, 16.0, 40.0, ACCENT, 100.0);
        let query = &self.app.browser.picker.query;
        let label = if query.is_empty() {
            "Search installed assets"
        } else {
            query
        };
        ui::popup_button(
            self.v,
            self.hits,
            [123.0, 34.0, 208.0, 16.0],
            label,
            Action::BrowserSearch,
        );
        ui::popup_button(
            self.v,
            self.hits,
            [335.0, 34.0, 126.0, 16.0],
            self.app.browser_theme_label(),
            Action::BrowserTheme,
        );
        let mut focused = None;
        for (offset, (index, id)) in ids
            .iter()
            .enumerate()
            .skip(page.saturating_mul(size))
            .take(size)
            .enumerate()
        {
            if self.appearance_tile(index, offset, id) {
                focused = Some(id.as_str());
            }
        }
        let detail = focused
            .or_else(|| self.draft.current_asset())
            .unwrap_or("Original fitted artwork");
        if let Some(entry) = self.app.catalog.get(detail) {
            ui::text_px(self.v, &entry.display_name, 123.0, 53.0, INK, 338.0);
        }
        ui::text_px(self.v, detail, 123.0, 63.0, MUTED, 338.0);
        if ids.is_empty() {
            ui::text_px(
                self.v,
                "No matches. Clear search or choose another theme.",
                123.0,
                88.0,
                MUTED,
                338.0,
            );
        }
        if let Some(error) = &self.draft.error {
            crate::editor::operation_feedback::draw_field_error(
                self.v,
                error,
                [16.0, 216.0],
                94,
                3,
            );
        } else {
            ui::text_px(
                self.v,
                "Choose a tile to update the draft. Back leaves it unchanged.",
                123.0,
                222.0,
                MUTED,
                338.0,
            );
        }
        self.control([16.0, 55.0, 95.0], "Back", Command::Back, true);
        ui::popup_button(
            self.v,
            self.hits,
            [16.0, 76.0, 95.0, 16.0],
            if self.app.browser.compact {
                "Larger tiles"
            } else {
                "Smaller tiles"
            },
            Action::ThumbnailSize,
        );
        self.appearance_pages(page, ids.len().div_ceil(size).max(1));
    }

    fn appearance_tile(&mut self, index: usize, offset: usize, id: &str) -> bool {
        let tile = tile_bounds(offset, self.app.browser.compact);
        let name = self
            .app
            .catalog
            .get(id)
            .map_or(id, |entry| entry.display_name.as_str());
        let selected = self.draft.current_asset() == Some(id);
        let ready = if self.draft.browsing_skins() {
            self.app.browser.verified_sheet(id)
        } else {
            self.app.browser.image(id).is_some()
        };
        let action = Action::Physical(Command::Choose(index));
        ui::button(
            self.v,
            self.hits,
            tile.bounds,
            "",
            action,
            !self.draft.browsing_skins() || ready,
        );
        if let Some(hit) = self.hits.last_mut() {
            hit.label = if selected {
                format!("{name} (selected)")
            } else {
                name.to_owned()
            };
        }
        let [x, y, width, _] = tile.caption;
        let caption = if self.draft.browsing_skins() {
            name.rsplit_once(" / ").map_or(name, |(_, variant)| variant)
        } else {
            name
        };
        ui::text_px(
            self.v,
            caption,
            x,
            y,
            if selected { ACCENT } else { INK },
            width,
        );
        if selected {
            ui::rect(self.v, [x, y + 7.0, width, 1.0], ACCENT);
        }
        if !ready {
            let [left, top, _, _] = tile.image;
            let state = if self.app.browser.pending() {
                "Wait"
            } else {
                "N/A"
            };
            ui::text_px(self.v, state, left, top + 6.0, MUTED, width);
        }

        self.app.focused_action() == Some(action)
    }

    fn appearance_pages(&mut self, page: usize, pages: usize) {
        if page > 0 {
            ui::popup_button(
                self.v,
                self.hits,
                [123.0, 243.0, 80.0, 15.0],
                "< Previous",
                Action::Page(false),
            );
        }
        ui::text_px(
            self.v,
            &format!("{} / {pages}", page.saturating_add(1)),
            220.0,
            247.0,
            INK,
            90.0,
        );
        if page.saturating_add(1) < pages {
            ui::popup_button(
                self.v,
                self.hits,
                [313.0, 243.0, 80.0, 15.0],
                "Next >",
                Action::Page(true),
            );
        }
    }
}
