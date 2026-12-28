//! Fixed engine sheets embedded from their catalogued image files.

use super::{RawImage, decode_image};

/// The closed set of repository images required by infallible engine accessors.
/// External images never enter this path; their decoder errors are propagated.
#[derive(Clone, Copy)]
pub enum BuiltinImage {
    FontAtlas,
    EditorFont,
    DecalAtlas,
    MissingTexture,
    EmergencyWhite,
}

impl BuiltinImage {
    /// Decodes an immutable build resource. A failure indicates a broken build.
    #[expect(
        clippy::expect_used,
        reason = "Only the fixed engine images embedded with include_bytes! reach this accessor. External images use fallible decoding."
    )]
    pub(crate) fn decode(self) -> RawImage {
        let bytes: &[u8] = match self {
            Self::EditorFont => include_bytes!("../../../assets/shared/ui/editor_font.webp"),
            Self::FontAtlas => include_bytes!("../../../assets/shared/ui/font_01.webp"),
            Self::DecalAtlas => {
                include_bytes!("../../../assets/shared/decals/validation_atlas_01.webp")
            }
            Self::MissingTexture => {
                include_bytes!("../../../assets/shared/textures/missing_01.webp")
            }
            Self::EmergencyWhite => {
                include_bytes!("../../../assets/shared/textures/white_fallback_01.webp")
            }
        };
        // These fixed engine sheets are baseline resources, not cancellable
        // map input. Restore the caller's scope before its next checkpoint;
        // cancellation/admission errors must not become asset-invariant panics.
        let _engine_resource_scope = crate::engine::resources::enter(None);
        decode_image(bytes).expect("the embedded engine image is a validated repository resource")
    }
}
