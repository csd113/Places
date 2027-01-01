//! Weak immutable image identity avoids repeated content hashing at commit.
use super::RawImage;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

/// Model families share exact pixels independently of resource path. Semantic,
/// quality and wrapping remain separate `TextureKey` fields. A content key has
/// no mutable logical revision prefix to evict a different family's atlas.
pub fn model_image_key(image: &RawImage) -> String {
    format!(
        "model-image-v1:{}:{}:{}",
        image.width,
        image.height,
        crate::engine::package::hash::sha256_hex(&image.rgba)
    )
}

#[derive(Clone, Debug, Default)]
pub struct ModelImageKeys(HashMap<usize, (Weak<RawImage>, String)>);
impl ModelImageKeys {
    pub fn get(&self, image: &Arc<RawImage>) -> Option<String> {
        self.0
            .get(&Arc::as_ptr(image).addr())
            .filter(|(source, _)| {
                source
                    .upgrade()
                    .is_some_and(|live| Arc::ptr_eq(&live, image))
            })
            .map(|(_, key)| key.clone())
    }
    pub fn key(&mut self, image: &Arc<RawImage>) -> String {
        if let Some(key) = self.get(image) {
            return key;
        }
        let key = model_image_key(image);
        self.remember(Arc::downgrade(image), key.clone());
        key
    }
    pub fn remember(&mut self, source: Weak<RawImage>, key: String) {
        let _previous = self.0.insert(source.as_ptr().addr(), (source, key));
    }
    pub fn retain_live(&mut self) {
        self.0.retain(|_, (image, _)| image.strong_count() != 0);
    }
}
