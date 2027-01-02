//! Measurement, fitting and wrapping for the shared bitmap font.

/// Pixel width of `text` at `scale` in the 480x272 reference space.
///
/// Every glyph — including an unsupported character — advances exactly
/// `8 * scale` pixels, so this is exact rather than an estimate.
#[must_use]
pub fn text_width(text: &str, scale: f32) -> f32 {
    let characters = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
    f32::from(characters).mul_add(8.0 * scale, 0.0)
}

/// Truncates `text` with a trailing `...` so it fits `max_width` pixels.
///
/// Level names and loader diagnostics are arbitrary strings; a name that would
/// run past the panel is shortened rather than allowed to bleed over the
/// screen edge (there is no scissor rectangle on the UI pass).
#[must_use]
pub fn fit_text(text: &str, max_width: f32, scale: f32) -> String {
    /// Upper bound on the characters a single fitted line may occupy.
    const MAX_FITTED_CHARS: usize = 512;
    let char_w = 8.0 * scale;
    if char_w <= 0.0 {
        return text.to_string();
    }
    let mut max_chars = 0usize;
    let mut used = 0.0_f32;
    while used + char_w <= max_width && max_chars < MAX_FITTED_CHARS {
        used += char_w;
        max_chars = max_chars.saturating_add(1);
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{kept}...")
}

/// Word-wraps `text` to measured pixel width at the active glyph scale.
///
/// The bitmap font advances exactly `8 * scale` pixels per character, so this
/// is a real measurement rather than a character-count estimate. Long words
/// break at a character boundary; paragraph breaks are preserved as empty
/// lines. No text is discarded or ellipsized.
#[must_use]
pub fn wrap_text(text: &str, max_width: f32, scale: f32) -> Vec<String> {
    let advance = 8.0 * scale;
    if !advance.is_finite() || advance <= 0.0 || !max_width.is_finite() || max_width <= 0.0 {
        return vec![text.to_string()];
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "A positive finite ratio is floored before conversion; any huge value saturates above the line width and is harmless."
    )]
    let max_chars = ((max_width / advance).floor() as usize).max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let word_len = word.chars().count();
            if !line.is_empty()
                && line
                    .chars()
                    .count()
                    .saturating_add(word_len)
                    .saturating_add(1)
                    > max_chars
            {
                lines.push(line.trim_end().to_string());
                line.clear();
            }
            if word_len > max_chars {
                for character in word.chars() {
                    if line.chars().count() >= max_chars {
                        lines.push(line.trim_end().to_string());
                        line.clear();
                    }
                    line.push(character);
                }
            } else {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
        }
        lines.push(line.trim_end().to_string());
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}
