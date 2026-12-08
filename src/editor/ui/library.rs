//! Theme-filtered actual model/material previews with keyboard and paging.
use super::{
    Action, Hit, INK, MUTED, button,
    dock::{Catalog, Tab},
    popup_button, rect, text, text_px,
};
use crate::editor::{
    App,
    browser::{choice_action, dock_catalog_top, dock_tile_bounds, tile_bounds},
    document::ObjectId,
    gameplay_actions::GameplayChoice,
};
use crate::engine::render::Vertex;

pub(in crate::editor) fn draw_library(
    app: &App,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    materials: bool,
    page: usize,
) {
    draw_grid(app, v, hits, &app.library(materials), page, None);
}

pub(in crate::editor) fn draw_grid(
    app: &App,
    v: &mut Vec<Vertex>,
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
        &search_label(app, "Search assets..."),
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

fn draw_material_target(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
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
    v: &mut Vec<Vertex>,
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
        let [x, y, width, height] = tile_bounds(
            index.checked_rem(page_size).unwrap_or(0),
            app.browser.compact,
        );
        popup_button(
            v,
            hits,
            [
                x,
                y,
                if app.browser.compact { 54.0 } else { 64.0 },
                height + 8.0,
            ],
            "",
            choice_action(choice, index),
        );
        if app.browser.image(id).is_none() {
            text(v, app.browser.feedback(id), x + 2.0, y + 10.0, MUTED, 8);
        }
        let chosen = app.asset_catalog().is_some() && app.chosen_asset() == Some(id);
        let assigned = app.asset_catalog().is_some() && app.asset_assigned(id);
        if chosen || assigned {
            let color = if chosen {
                super::ACCENT
            } else {
                [0.37, 0.86, 0.71, 1.0]
            };
            for edge in [
                [x - 1.0, y - 1.0, width + 2.0, 1.0],
                [x - 1.0, y + height, width + 2.0, 1.0],
                [x - 1.0, y, 1.0, height],
                [x + width, y, 1.0, height],
            ] {
                rect(v, edge, color);
            }
        }
        let name = app.catalog.get(id).map_or_else(
            || crate::editor::browser::door_name(id),
            |e| e.display_name.as_str(),
        );
        text(
            v,
            name,
            x,
            y + height + 1.0,
            if assigned {
                [0.37, 0.86, 0.71, 1.0]
            } else {
                INK
            },
            if app.browser.compact { 13 } else { 16 },
        );
        if app.focused_action() == Some(choice_action(choice, index)) {
            focused = Some(id.as_str());
        }
    }
    focused
}

/// Inline catalog tiles occupy the left dock; the modal catalog remains available
/// for contextual selectors. Both use the same bounded committed-image cache.
pub(in crate::editor) fn draw_dock(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let top = dock_catalog_top(app.dock.tab);
    let placeholder = match app.dock.catalog {
        Catalog::Materials => "Search materials...",
        Catalog::Models => "Search props...",
        Catalog::Fixtures => "Search fixtures...",
        Catalog::Doors => "Search doors...",
    };
    button(
        v,
        hits,
        [5.0, top, 90.0, 11.0],
        &search_label(app, placeholder),
        Action::BrowserSearch,
        true,
    );
    if app.dock.catalog == Catalog::Doors {
        text(v, "Built-in door styles", 7.0, top + 16.0, MUTED, 23);
    } else {
        button(
            v,
            hits,
            [
                5.0,
                top + 13.0,
                if app.dock.tab == Tab::Build {
                    59.0
                } else {
                    90.0
                },
                10.0,
            ],
            app.browser_theme_label(),
            Action::BrowserTheme,
            true,
        );
    }
    let ids = app.dock_choices();
    let focused = draw_dock_tiles(app, v, hits, &ids);
    if ids.is_empty() {
        let results_y = if app.dock.tab == Tab::Build {
            205.0
        } else {
            top + 36.0
        };
        text(v, "No matching assets", 7.0, results_y, INK, 25);
        text(
            v,
            "Clear search to browse",
            7.0,
            results_y + 10.0,
            MUTED,
            25,
        );
    }
    draw_dock_pages(app, v, hits, &ids, top);
    draw_dock_actions(app, v, hits);
    draw_dock_details(app, v, focused);
}

fn draw_dock_pages(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>, ids: &[String], top: f32) {
    let page_size = app.dock_page_size();
    let final_page = ids
        .len()
        .saturating_sub(1)
        .checked_div(page_size)
        .unwrap_or(0);
    if app.dock.tab == Tab::Build {
        button(
            v,
            hits,
            [66.0, top + 13.0, 13.0, 10.0],
            "<",
            Action::Page(false),
            app.dock.page > 0,
        );
        button(
            v,
            hits,
            [82.0, top + 13.0, 13.0, 10.0],
            ">",
            Action::Page(true),
            app.dock.page < final_page,
        );
        return;
    }
    button(
        v,
        hits,
        [5.0, 220.0, 26.0, 10.0],
        "Prev",
        Action::Page(false),
        app.dock.page > 0,
    );
    text(
        v,
        &format!(
            "{} / {}",
            app.dock.page.saturating_add(1),
            final_page.saturating_add(1)
        ),
        35.0,
        222.0,
        MUTED,
        13,
    );
    button(
        v,
        hits,
        [65.0, 220.0, 30.0, 10.0],
        "Next >",
        Action::Page(true),
        app.dock.page < final_page,
    );
}

fn search_label(app: &App, placeholder: &str) -> String {
    if app.dock.search && app.focused_action() == Some(Action::BrowserSearch) {
        format!("{}|", app.browser.query)
    } else if app.browser.query.is_empty() {
        placeholder.into()
    } else {
        app.browser.query.clone()
    }
}

fn draw_dock_tiles<'a>(
    app: &App,
    v: &mut Vec<Vertex>,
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
        let [x, y, width, height] = dock_tile_bounds(offset, app.dock.tab);
        button(
            v,
            hits,
            [x, y, width, height + 7.0],
            "",
            Action::DockChoose(index),
            app.document.is_some(),
        );
        if app.browser.image(id).is_none() {
            text(
                v,
                if app.browser.feedback(id) == "Preview unavailable" {
                    "No image"
                } else {
                    "Loading..."
                },
                x + 2.0,
                y + 12.0,
                MUTED,
                10,
            );
        }
        let name = app.catalog.get(id).map_or_else(
            || crate::editor::browser::door_name(id),
            |entry| entry.display_name.as_str(),
        );
        let selected = app.browser.dock_choice(app.dock.catalog) == Some(id);
        let assigned = app.popup.is_none() && app.asset_assigned(id);
        if selected {
            for edge in [
                [x - 0.6, y - 0.6, width + 1.2, 0.6],
                [x - 0.6, y + height, width + 1.2, 0.6],
                [x - 0.6, y, 0.6, height],
                [x + width, y, 0.6, height],
            ] {
                rect(v, edge, super::ACCENT);
            }
        }
        text(
            v,
            &format!("{}{name}", if assigned { "* " } else { "" }),
            x,
            y + height + 1.0,
            if selected { super::ACCENT } else { INK },
            11,
        );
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

fn draw_dock_details(app: &App, v: &mut Vec<Vertex>, focused: Option<&str>) {
    if app.popup.is_some() || app.compile.is_some() || app.viewport.local_progress().is_some() {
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
    let start = v.len();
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
    super::dock::anchor_bottom(app, v.get_mut(start..).unwrap_or_default(), &mut []);
}

fn draw_asset_identity(
    v: &mut Vec<Vertex>,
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

fn draw_dock_actions(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    if app.popup.is_some() {
        return;
    }
    let compact = app.dock.tab == Tab::Build;
    let operations = app.asset_operations();
    let chosen = app
        .chosen_asset()
        .map_or("Choose an asset", |id| asset_name(app, id));
    text(v, chosen, 5.0, if compact { 224.0 } else { 179.0 }, INK, 23);
    let y = if compact { 232.0 } else { 189.0 };
    let focused_operation = operations
        .iter()
        .copied()
        .find(|operation| app.focused_action() == Some(Action::Asset(*operation)));
    for (index, (&operation, x)) in operations.iter().zip([5.0, 52.0]).enumerate() {
        let target = app.asset_target(operation);
        button(
            v,
            hits,
            [
                x,
                y,
                if compact { 28.0 } else { 43.0 },
                if compact { 10.0 } else { 11.0 },
            ],
            operation.label(),
            Action::Asset(operation),
            target.is_ok(),
        );
        let (detail, color) = match &target {
            Ok(label) => (label.as_str(), INK),
            Err(reason) => (*reason, MUTED),
        };
        if compact && focused_operation.map_or(index != 0, |focused| focused != operation) {
            // The compact dock has room for one measured detail line. Show
            // the focused operation's reason rather than overprinting both.
            continue;
        }
        let detail_y = if index == 0 { 202.0 } else { 211.0 };
        text(
            v,
            detail,
            if compact { 36.0 } else { 5.0 },
            if compact { y + 2.0 } else { detail_y },
            color,
            if compact {
                15
            } else if index == 1 && app.dock.catalog == Catalog::Models {
                14
            } else {
                23
            },
        );
    }
    if !compact
        && app.dock.catalog == Catalog::Materials
        && matches!(app.selected, Some(ObjectId::Room(_)))
    {
        button(
            v,
            hits,
            [52.0, y, 43.0, 11.0],
            material_surface_label(app),
            Action::MaterialTarget,
            true,
        );
    }
    if app.dock.catalog == Catalog::Models {
        button(
            v,
            hits,
            [62.0, 207.0, 37.0, 11.0],
            "Physics",
            Action::OpenPhysicsProp,
            app.document.is_some()
                && app.placement.is_none()
                && app.escalator.is_none()
                && app.elevators.mode.is_none(),
        );
    }
}

fn draw_popup_actions(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    if app.chosen_asset().is_none()
        && let Some(catalog) = app.asset_catalog()
    {
        let field = match catalog {
            Catalog::Models => Action::Assets,
            Catalog::Fixtures => Action::GamePick(GameplayChoice::Fixture),
            Catalog::Doors => Action::DoorAssets,
            Catalog::Materials => match app.material_target() {
                crate::editor::asset_actions::MaterialTarget::WallFace(_, side) => {
                    Action::WallSideMaterials(side)
                }
                crate::editor::asset_actions::MaterialTarget::Surface
                | crate::editor::asset_actions::MaterialTarget::Ceiling => Action::Materials,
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
        crate::editor::asset_actions::MaterialTarget::Ceiling
    ) {
        "Ceiling"
    } else {
        "Surface"
    }
}
