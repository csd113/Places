//! The normal installed browser is nested inside the existing prop draft.
//! Browsing and backing out never write to the document.

use std::rc::Rc;

use super::{App, Draft, Field, Input, List, Page, Popup};
use crate::editor::browser::{Browser, ChoiceKind, character_sheet};
use crate::engine::assets::AssetCatalog;

pub(super) struct Picker {
    kind: ChoiceKind,
    page: usize,
    pending_input: Option<Input>,
}

impl Draft {
    pub(in crate::editor) fn browser_page(&self, app: &App) -> Option<(Rc<[String]>, usize)> {
        let picker = self.picker.as_ref()?;
        Some((app.browser.choices(picker.kind), picker.page))
    }

    pub(in crate::editor) const fn reset_browser_page(&mut self) {
        if let Some(picker) = &mut self.picker {
            picker.page = 0;
        }
    }

    pub(in crate::editor) const fn browsing_skins(&self) -> bool {
        matches!(
            &self.picker,
            Some(Picker {
                kind: ChoiceKind::CharacterTextures,
                page: _,
                pending_input: _,
            })
        )
    }

    pub(super) fn appearance_focus(&self) -> crate::editor::ui::ControlId {
        let command = self
            .active
            .as_ref()
            .map_or(super::Command::Browse, |input| {
                super::Command::Input(input.field)
            });
        crate::editor::ui::ControlId::popup(super::Action::Physical(command))
    }

    pub(super) fn current_asset(&self) -> Option<&str> {
        if self.page == Page::Materials {
            self.properties
                .material_overrides
                .get(&self.slot)
                .map(String::as_str)
        } else {
            self.properties.character_texture.as_deref()
        }
    }

    pub(super) fn asset_allowed(&self, list: List) -> Result<(), &'static str> {
        let p = &self.properties;
        match list {
            List::Material => {
                if usize::from(self.slot) >= self.model.slots {
                    return Err(
                        "Wait for the installed model and choose an existing material slot.",
                    );
                }
                if !self.model.static_only
                    || p.physics.is_some()
                    || p.float.is_some()
                    || p.character_texture.is_some()
                {
                    return Err(
                        "Material replacement needs static scenery without components, bindings, a skin, physics, floating or shadow-only rendering.",
                    );
                }
            }
            List::Texture => {
                if !matches!(self.model.id.as_str(), "mannequin" | "core:mannequin_black") {
                    return Err("Fitted skins require a canonical mannequin.");
                }
                if p.physics.is_some()
                    || p.float.is_some()
                    || p.span.is_some()
                    || !p.material_overrides.is_empty()
                {
                    return Err(
                        "Clear physics, floating, span and material overrides before assigning a skin.",
                    );
                }
            }
            List::Group | List::Part | List::Point | List::Slot | List::Light => {
                return Err("Choose a material slot or a character texture.");
            }
        }
        Ok(())
    }

    pub(super) fn browse(&mut self, browser: &mut Browser) -> Result<(), String> {
        let (list, kind) = if self.page == Page::Materials {
            (List::Material, ChoiceKind::Materials)
        } else if self.page == Page::Model {
            (List::Texture, ChoiceKind::CharacterTextures)
        } else {
            return Err("Open Model or Materials to browse fitted assets.".into());
        };
        self.asset_allowed(list)?;
        browser.reset_picker();
        browser.recheck_previews();
        self.picker = Some(Picker {
            kind,
            page: 0,
            pending_input: self.active.take(),
        });
        Ok(())
    }

    pub(super) fn back_to_properties(&mut self) {
        if let Some(picker) = self.picker.take() {
            self.active = picker.pending_input;
        }
    }

    pub(super) fn choose(
        &mut self,
        index: usize,
        catalog: &AssetCatalog,
        browser: &Browser,
    ) -> Result<(), String> {
        let kind = self
            .picker
            .as_ref()
            .ok_or("Open the asset browser first.")?
            .kind;
        let choices = browser.choices(kind);
        let selected = choices
            .get(index)
            .ok_or("That choice changed. Search for the asset again.")?;
        let field = if self.browsing_skins() {
            if !browser.verified_sheet(selected) {
                return Err("Choose a verified opaque 1024 x 1024 character texture.".into());
            }
            Field::Texture
        } else {
            Field::Material
        };
        self.set(field, selected, catalog)?;
        self.picker = None;
        Ok(())
    }

    pub(super) fn check_appearance(&self, catalog: &AssetCatalog) -> Result<(), String> {
        if let Some(id) = &self.properties.character_texture {
            self.asset_allowed(List::Texture)?;
            let path = character_sheet(catalog, id)
                .ok_or_else(|| format!("Character texture '{id}' is not installed."))?;
            drop(crate::engine::props::load_character_texture(
                crate::engine::paths::assets()?,
                path,
                id,
            )?);
        }
        for (&slot, id) in &self.properties.material_overrides {
            if usize::from(slot) >= self.model.slots || catalog.material(id).is_none() {
                return Err(format!(
                    "Slot {slot} or its material '{id}' is unavailable. Check the installed model and choose a fitted material."
                ));
            }
        }
        Ok(())
    }
}

impl App {
    pub(in crate::editor) fn page_physical(&mut self, forward: bool) -> bool {
        let size = self.browser_page_size();
        let Some(Popup::Physical(draft)) = &mut self.popup else {
            return false;
        };
        let Some(picker) = &mut draft.picker else {
            return false;
        };
        let count = self.browser.choices(picker.kind).len();
        picker.page = if forward {
            picker
                .page
                .saturating_add(1)
                .min(count.saturating_sub(1).checked_div(size).unwrap_or(0))
        } else {
            picker.page.saturating_sub(1)
        };
        true
    }
}
