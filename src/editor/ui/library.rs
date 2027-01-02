//! Theme-filtered actual model/material previews with keyboard and paging.
use super::{
    Action, Hit, INK, MUTED, Paint, button,
    dock::{Catalog, Tab},
    popup_button, rect, text, text_px,
};
use crate::editor::{
    App,
    actions::gameplay::GameplayChoice,
    browser::{DockLayout, Tile, choice_action, tile_bounds},
    document::ObjectId,
};

pub(in crate::editor) fn draw_library(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    materials: bool,
    page: usize,
) {
    draw_grid(app, v, hits, &app.library(materials), page, None);
}

pub(in crate::editor) fn draw_grid(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    ids: &[String],
    page: usize,
    choice: Option<GameplayChoice>,
) {
    let page_size = app.browser_page_size();
    let asset_picker = app.asset_catalog().is_some();
    rect(
        v,
        [116.0, 43.0, 354.0, if asset_picker { 228.0 } else { 210.0 }],
        super::PANEL,
    );
    popup_button(
        v,
        hits,
        [123.0, 46.0, 170.0, 12.0],
        &search_label(app, "Search assets", &app.browser.picker.query),
        Action::BrowserSearch,
    );
    draw_material_target(app, v, hits);
    popup_button(
        v,
        hits,
        [370.0, 48.0, 92.0, 10.0],
        if app.browser.compact {
            "Tiles: Small"
        } else {
            "Tiles: Medium"
        },
        Action::ThumbnailSize,
    );
    let doors = matches!(app.popup, Some(crate::editor::actions::Popup::DoorAssets));
    if doors {
        text(v, "Shared / built-in door styles", 123.0, 63.0, INK, 70);
    } else {
        popup_button(
            v,
            hits,
            [123.0, 60.0, 240.0, 12.0],
            app.browser_theme_label(),
            Action::BrowserTheme,
        );
    }
    text(
        v,
        &format!(
            "{} / {}",
            page.saturating_add(1),
            (ids.len()
                .saturating_sub(1)
                .checked_div(page_size)
                .unwrap_or(0))
            .saturating_add(1)
        ),
        378.0,
        63.0,
        MUTED,
        20,
    );
    let focused = draw_tiles(app, v, hits, ids, page, choice);
    if ids.is_empty() {
        text(
            v,
            "No matches. Cmd/Ctrl A clears search.",
            130.0,
            110.0,
            INK,
            75,
        );
    }
    if asset_picker {
        draw_popup_actions(app, v, hits);
        if let Some(id) = app.chosen_asset() {
            draw_asset_identity(v, "Chosen", asset_name(app, id), id, [123.0, 213.0], INK);
        }
        if let Some(id) = focused.filter(|id| app.chosen_asset() != Some(*id)) {
            draw_asset_identity(
                v,
                "Focused",
                asset_name(app, id),
                id,
                [123.0, 253.0],
                super::ACCENT,
            );
        }
    } else if let Some(id) = focused {
        text_px(v, asset_name(app, id), 123.0, 222.0, INK, 352.0);
        text_px(v, id, 123.0, 242.0, MUTED, 352.0);
    }
    for (x, label, action) in [
        (123.0, "< Prev", Action::Page(false)),
        (184.0, "Next >", Action::Page(true)),
        (408.0, "Close", Action::ClosePopup),
    ] {
        popup_button(v, hits, [x, 231.0, 54.0, 9.0], label, action);
    }
}

fn draw_material_target(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if matches!(
        app.popup,
        Some(crate::editor::actions::Popup::Library {
            materials: true,
            page: _,
            wall_side: _
        })
    ) && matches!(
        app.selected,
        Some(crate::editor::document::ObjectId::Room(_))
    ) {
        popup_button(
            v,
            hits,
            [300.0, 48.0, 62.0, 10.0],
            material_surface_label(app),
            Action::MaterialTarget,
        );
    }
    if let Some(crate::editor::actions::Popup::Library {
        wall_side: Some((_, side)),
        materials: _,
        page: _,
    }) = app.popup
    {
        text(v, &format!("{} face", side.label()), 300.0, 49.0, INK, 20);
        button(
            v,
            hits,
            [302.0, 231.0, 102.0, 9.0],
            "Inherit wall material",
            Action::ResetWallSideMaterial,
            app.placement.is_none() && app.escalator.is_none() && app.elevators.mode.is_none(),
        );
    }
}

fn draw_tiles<'a>(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    ids: &'a [String],
    page: usize,
    choice: Option<GameplayChoice>,
) -> Option<&'a str> {
    let page_size = app.browser_page_size();
    let mut focused = None;
    for (index, id) in ids
        .iter()
        .enumerate()
        .skip(page.saturating_mul(page_size))
        .take(page_size)
    {
        let tile = tile_bounds(
            index.checked_rem(page_size).unwrap_or(0),
            app.browser.compact,
        );
        popup_button(v, hits, tile.bounds, "", choice_action(choice, index));
        if let Some(hit) = hits.last_mut() {
            hit.label.push_str(asset_name(app, id));
        }
        draw_tile(app, v, &tile, id);
        if app.focused_action() == Some(choice_action(choice, index)) {
            focused = Some(id.as_str());
        }
    }
    focused
}

fn draw_tile(app: &App, v: &mut Paint<'_>, tile: &Tile, id: &str) {
    let [x, y, width, height] = tile.image;
    if app.browser.image(id).is_none() {
        let missing = app.browser.feedback(id) == "Preview unavailable";
        let label = match (missing, width < 32.0) {
            (true, true) => "N/A",
            (false, true) => "Wait",
            (true, false) => "No image",
            (false, false) => "Loading",
        };
        let left = (width - crate::engine::render::text::text_width(label, 0.5)).mul_add(0.5, x);
        text_px(v, label, left, (height - 7.0).mul_add(0.5, y), MUTED, width);
    }
    let chosen = app.chosen_asset() == Some(id);
    let assigned = app.asset_catalog().is_some() && app.asset_assigned(id);
    let color = if chosen {
        super::ACCENT
    } else if assigned {
        [0.37, 0.86, 0.71, 1.0]
    } else {
        INK
    };
    if chosen || assigned {
        for edge in [
            [x - 0.6, y - 0.6, width + 1.2, 0.6],
            [x - 0.6, y + height, width + 1.2, 0.6],
            [x - 0.6, y, 0.6, height],
            [x + width, y, 0.6, height],
        ] {
            rect(v, edge, color);
        }
    }
    let name = asset_name(app, id);
    let caption = format!("{}{name}", if assigned { "* " } else { "" });
    tile_caption(v, &caption, tile.caption, color);
}

fn tile_caption(v: &mut Paint<'_>, name: &str, [x, y, width, height]: [f32; 4], color: [f32; 4]) {
    if height >= 15.0 && crate::engine::render::text::text_width(name, 0.5) > width {
        // Break between words. If even the first word is too wide, keep
        // the second line for the variant instead of a stray final letter.
        let mut breaks = name.match_indices(' ').map(|(i, _)| name.split_at(i));
        if let Some(first) = breaks.next() {
            let (head, tail) = breaks
                .take_while(|(head, _)| crate::engine::render::text::text_width(head, 0.5) <= width)
                .last()
                .unwrap_or(first);
            text_px(v, head, x, y, color, width);
            text_px(v, tail.trim_start(), x, y + 8.0, color, width);
            return;
        }
    }
    text_px(v, name, x, (height - 7.0).mul_add(0.5, y), color, width);
}

pub(in crate::editor) fn draw_dock(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let layout = app.dock_layout();
    let placeholder = match app.dock.catalog {
        Catalog::Materials => "Search materials",
        Catalog::Models => "Search props",
        Catalog::Fixtures => "Search fixtures",
        Catalog::Doors => "Search doors",
    };
    button(
        v,
        hits,
        DockLayout::row(layout.top),
        &search_label(app, placeholder, &app.dock.filter.query),
        Action::BrowserSearch,
        true,
    );
    let filter = layout.filter();
    if app.dock.catalog == Catalog::Doors {
        text_px(
            v,
            "Built-in door styles",
            filter[0] + 2.0,
            filter[1] + 2.0,
            MUTED,
            filter[2] - 4.0,
        );
    } else {
        button(
            v,
            hits,
            filter,
            match app.theme_name(app.dock.filter.theme) {
                "All themes" if layout.inline_pager() => "Themes",
                "Retro Bowling & Arcade" if layout.inline_pager() => "Bowling",
                theme => theme,
            },
            Action::BrowserTheme,
            true,
        );
    }
    let ids = app.dock_choices();
    let focused = draw_dock_tiles(app, v, hits, &ids);
    if ids.is_empty() {
        let [x, y, _, _] = layout.tile(0).bounds;
        text(v, "No matching assets", x, y + 2.0, INK, 23);
        text(v, "Clear search to browse", x, y + 12.0, MUTED, 23);
    }
    draw_dock_actions(app, v, hits, focused);
    draw_dock_pages(app, v, hits, ids.len(), layout);
    draw_dock_details(app, v, focused);
}

fn draw_dock_pages(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    count: usize,
    layout: DockLayout,
) {
    let pages = count.div_ceil(app.dock_page_size()).max(1);
    let page = app.dock.page.saturating_add(1);
    let [prev, [x, y, width, height], next] = layout.pager();
    button(
        v,
        hits,
        prev,
        if layout.inline_pager() { "<" } else { "Prev" },
        Action::Page(false),
        page > 1,
    );
    {
        let label = format!("{page}/{pages}");
        let left = (width - crate::engine::render::text::text_width(&label, 0.5))
            .max(0.0)
            .mul_add(0.5, x);
        text_px(
            v,
            &label,
            left,
            (height - 7.0).mul_add(0.5, y),
            MUTED,
            width,
        );
    }
    button(
        v,
        hits,
        next,
        if layout.inline_pager() { ">" } else { "Next" },
        Action::Page(true),
        page < pages,
    );
}

fn search_label(app: &App, placeholder: &str, query: &str) -> String {
    if app.dock.search && app.focused_action() == Some(Action::BrowserSearch) {
        format!("{query}|")
    } else if query.is_empty() {
        placeholder.into()
    } else {
        query.into()
    }
}

fn draw_dock_tiles<'a>(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    ids: &'a [String],
) -> Option<&'a str> {
    let page_size = app.dock_page_size();
    let mut focused = None;
    for (offset, (index, id)) in ids
        .iter()
        .enumerate()
        .skip(app.dock.page.saturating_mul(page_size))
        .take(page_size)
        .enumerate()
    {
        let tile = app.dock_layout().tile(offset);
        button(
            v,
            hits,
            tile.bounds,
            "",
            Action::DockChoose(index),
            app.document.is_some(),
        );
        if let Some(hit) = hits.last_mut() {
            hit.label.push_str(asset_name(app, id));
        }
        draw_tile(app, v, &tile, id);
        if app.focused_action() == Some(Action::DockChoose(index)) {
            focused = Some(id.as_str());
        }
    }
    focused
}

fn asset_name<'a>(app: &'a App, id: &'a str) -> &'a str {
    app.catalog.get(id).map_or_else(
        || crate::editor::browser::door_name(id),
        |entry| entry.display_name.as_str(),
    )
}

fn draw_dock_details(app: &App, v: &mut Paint<'_>, focused: Option<&str>) {
    if app.popup.is_some() || app.compile.is_some() {
        return;
    }
    let chosen = app.chosen_asset();
    let details = [
        chosen.map(|id| ("Chosen", id, INK)),
        focused
            .filter(|&id| Some(id) != chosen)
            .map(|id| ("Focused", id, super::ACCENT)),
    ];
    let count = f32::from(u8::try_from(details.iter().flatten().count()).unwrap_or(0));
    let mut y = count.mul_add(-20.0, 252.0);
    let start = v.mark();
    for (role, id, color) in details.into_iter().flatten() {
        let name = asset_name(app, id);
        let columns = role
            .chars()
            .count()
            .saturating_add(2)
            .saturating_add(name.chars().count())
            .max(id.chars().count());
        let width = f32::from(u16::try_from(columns).unwrap_or(0))
            .mul_add(4.0, 12.0)
            .min(366.0);
        rect(v, [109.0, y, width, 20.0], super::PANEL);
        draw_asset_identity(v, role, name, id, [115.0, y + 2.0], color);
        y += 20.0;
    }
    super::dock::anchor_bottom(app, v.since(start), &mut []);
}

fn draw_asset_identity(
    v: &mut Paint<'_>,
    role: &str,
    name: &str,
    id: &str,
    [x, y]: [f32; 2],
    color: [f32; 4],
) {
    let width = 475.0 - x;
    text_px(v, &format!("{role}  {name}"), x, y, color, width);
    text_px(v, id, x, y + 9.0, MUTED, width);
}

fn draw_dock_actions(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, focused: Option<&str>) {
    if app.popup.is_some() {
        return;
    }
    let compact = app.dock.tab == Tab::Build;
    let chosen = app.chosen_asset();
    if !compact {
        let label = focused
            .or(chosen)
            .map_or("Choose an asset", |id| asset_name(app, id));
        text_px(
            v,
            label,
            5.0,
            181.0,
            if focused.is_some() {
                super::ACCENT
            } else {
                INK
            },
            94.0,
        );
    }
    let y = if compact { 224.0 } else { 190.0 };
    let mut previous = None;
    for (index, &operation) in app.asset_operations().iter().enumerate() {
        let target = app.asset_target(operation);
        let bounds = if compact {
            [5.0, y, 27.0, 11.0]
        } else {
            DockLayout::pair(y, index != 0)
        };
        button(
            v,
            hits,
            bounds,
            operation.label(),
            Action::Asset(operation),
            target.is_ok(),
        );
        let (detail, color) = match target {
            Ok(label) => (label, INK),
            Err(reason) => (reason.to_owned(), MUTED),
        };
        if previous.as_ref() == Some(&detail)
            || (!compact && chosen.is_none() && detail == "Choose an asset")
        {
            continue;
        }
        let [left, top, width] = if compact {
            [35.0, y + 2.0, 64.0]
        } else if index == 0 {
            [5.0, 203.0, 94.0]
        } else {
            [
                5.0,
                213.0,
                if app.dock.catalog == Catalog::Models {
                    54.0
                } else {
                    94.0
                },
            ]
        };
        text_px(v, &detail, left, top, color, width);
        previous = Some(detail);
    }
    if !compact
        && app.dock.catalog == Catalog::Materials
        && matches!(app.selected, Some(ObjectId::Room(_)))
    {
        button(
            v,
            hits,
            DockLayout::pair(y, true),
            material_surface_label(app),
            Action::MaterialTarget,
            true,
        );
    }
    if app.dock.catalog == Catalog::Models {
        button(
            v,
            hits,
            [62.0, 211.0, 37.0, 10.0],
            "Physics",
            Action::OpenPhysicsProp,
            app.document.is_some()
                && app.placement.is_none()
                && app.escalator.is_none()
                && app.elevators.mode.is_none(),
        );
    }
}

fn draw_popup_actions(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if app.chosen_asset().is_none()
        && let Some(catalog) = app.asset_catalog()
    {
        let field = match catalog {
            Catalog::Models => Action::Assets,
            Catalog::Fixtures => Action::GamePick(GameplayChoice::Fixture),
            Catalog::Doors => Action::DoorAssets,
            Catalog::Materials => match app.material_target() {
                crate::editor::actions::assets::MaterialTarget::WallFace(_, side) => {
                    Action::WallSideMaterials(side)
                }
                crate::editor::actions::assets::MaterialTarget::Surface
                | crate::editor::actions::assets::MaterialTarget::Ceiling => Action::Materials,
            },
        };
        if let Some((_label, name)) = super::inspector::asset_value(app, field) {
            text_px(v, &format!("Current  {name}"), 123.0, 222.0, MUTED, 352.0);
        }
    }
    let mut summary = String::new();
    for (&operation, x) in app.asset_operations().iter().zip([245.0, 302.0]) {
        let target = app.asset_target(operation);
        button(
            v,
            hits,
            [x, 231.0, 53.0, 9.0],
            operation.label(),
            Action::Asset(operation),
            target.is_ok(),
        );
        if let Err(reason) = target {
            if summary == reason {
                continue;
            }
            if app.chosen_asset().is_none() {
                reason.clone_into(&mut summary);
                continue;
            }
        }
        if !summary.is_empty() {
            summary.push_str("  /  ");
        }
        summary.push_str(operation.label());
        summary.push_str("  ");
        summary.push_str(match &target {
            Ok(label) => label,
            Err(reason) => reason,
        });
    }
    text(v, &summary, 123.0, 243.0, MUTED, 82);
}

const fn material_surface_label(app: &App) -> &'static str {
    if matches!(
        app.material_target(),
        crate::editor::actions::assets::MaterialTarget::Ceiling
    ) {
        "Ceiling"
    } else {
        "Surface"
    }
}
