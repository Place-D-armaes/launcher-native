use crate::instance::content::{catalog::types::ModCategory, model::DependencyKind};

pub fn dependency_kind(relation_type: u32) -> DependencyKind {
    match relation_type {
        1 => DependencyKind::Embedded,
        2 => DependencyKind::Optional,
        3 => DependencyKind::Required,
        4 => DependencyKind::Tool,
        5 => DependencyKind::Incompatible,
        6 => DependencyKind::Include,
        value => DependencyKind::Unknown(value.to_string()),
    }
}

/// Maps Sonata mod categories to CurseForge Minecraft Mod (`classId = 6`) category IDs.
pub fn category_id(category: ModCategory) -> Option<u32> {
    match category {
        ModCategory::WorldGeneration => Some(406),
        ModCategory::Mobs => Some(411),
        ModCategory::Technology => Some(412),
        ModCategory::Transportation => Some(414),
        ModCategory::Magic => Some(419),
        ModCategory::Storage => Some(420),
        ModCategory::Library => Some(421),
        ModCategory::Adventure => Some(422),
        ModCategory::Decoration => Some(424),
        ModCategory::Management | ModCategory::Social => Some(435),
        ModCategory::Food => Some(436),
        ModCategory::Utility => Some(5191),
        ModCategory::Optimization => Some(6814),
        ModCategory::Cursed | ModCategory::Economy => None,
    }
}

/// Converts CurseForge HTML descriptions into clean readable plain text with paragraph breaks.
pub fn html_to_plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();

    for ch in html.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buf
                    .trim()
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match tag.as_str() {
                    "br" | "br/" | "/p" | "/div" | "/h1" | "/h2" | "/h3" | "/h4" | "/h5"
                    | "/h6" | "/li" | "/tr" => {
                        if !out.ends_with("\n\n") {
                            out.push('\n');
                        }
                    }
                    "li" => {
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str("• ");
                    }
                    _ => {}
                }
                tag_buf.clear();
            } else {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else {
            out.push(ch);
        }
    }

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");

    let mut normalized = String::with_capacity(decoded.len());
    let mut consecutive_newlines = 0usize;
    for line in decoded.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            consecutive_newlines += 1;
            if consecutive_newlines == 1 && !normalized.is_empty() {
                normalized.push('\n');
            }
        } else {
            if !normalized.is_empty() {
                normalized.push('\n');
            }
            normalized.push_str(trimmed);
            consecutive_newlines = 0;
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_plain_text_strips_tags_and_preserves_lists_and_paragraphs() {
        let html = "<h2>Features</h2><p>Fast &amp; clean<br>LOD rendering</p><ul><li>First</li><li>Second</li></ul>";
        let plain = html_to_plain_text(html);
        assert!(plain.contains("Features"));
        assert!(plain.contains("Fast & clean"));
        assert!(plain.contains("• First"));
        assert!(plain.contains("• Second"));
        assert!(!plain.contains('<'));
    }
}
