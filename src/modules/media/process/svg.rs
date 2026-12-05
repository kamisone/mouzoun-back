//! SVG sanitizer: the file is parsed and written again from an allow-list, so what is served is
//! drawing markup only. Scripts, event handlers, `foreignObject`, links, external references
//! (`href` to anything but `#id` or an embedded raster image, `url(...)` to anything but
//! `#id`, `@import`) are removed. Text is kept (logos).

use std::fmt::Write as _;

use roxmltree::{Document, Node, NodeType, ParsingOptions};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Elements kept as they are (with their allowed attributes and children).
const ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "symbol",
    "use",
    "title",
    "desc",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "pattern",
    "image",
    "marker",
    "style",
    "filter",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
];

/// Removed with their content.
const DROPPED: &[&str] = &[
    "script",
    "foreignObject",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
    "canvas",
    "animate",
    "animateMotion",
    "animateTransform",
    "set",
    "handler",
    "listener",
    "metadata",
];

/// Elements whose tag is removed but whose children are kept (`<a>` around a shape).
const UNWRAPPED: &[&str] = &["a", "switch"];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SvgError {
    #[error("not a valid SVG file: {0}")]
    Invalid(String),
}

/// The sanitized document and its size in px (from `width`/`height`, else the `viewBox`).
#[derive(Debug)]
pub struct CleanSvg {
    pub markup: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub fn sanitize(source: &[u8]) -> Result<CleanSvg, SvgError> {
    let text = std::str::from_utf8(source).map_err(|_| SvgError::Invalid("not UTF-8".into()))?;
    let doc = Document::parse_with_options(
        text.trim_start_matches('\u{feff}'),
        ParsingOptions {
            allow_dtd: true,
            nodes_limit: 200_000,
        },
    )
    .map_err(|e| SvgError::Invalid(e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(SvgError::Invalid("the root element is not <svg>".into()));
    }
    let mut out = String::with_capacity(source.len());
    write_element(&mut out, root, true);
    let (width, height) = size(root);
    Ok(CleanSvg {
        markup: out,
        width,
        height,
    })
}

fn write_element(out: &mut String, node: Node<'_, '_>, is_root: bool) {
    let name = node.tag_name().name();
    let foreign_ns = node.tag_name().namespace().is_some_and(|ns| ns != SVG_NS);
    if foreign_ns || DROPPED.contains(&name) {
        return;
    }
    if UNWRAPPED.contains(&name) {
        write_children(out, node);
        return;
    }
    if !ELEMENTS.contains(&name) {
        return;
    }
    if name == "style" {
        let css: String = node.children().filter_map(|c| c.text()).collect();
        if css_is_safe(&css) {
            out.push_str("<style>");
            escape_text(out, &css);
            out.push_str("</style>");
        }
        return;
    }
    out.push('<');
    out.push_str(name);
    if is_root {
        let _ = write!(out, " xmlns=\"{SVG_NS}\"");
        if uses_xlink(node) {
            let _ = write!(out, " xmlns:xlink=\"{XLINK_NS}\"");
        }
    }
    for attr in node.attributes() {
        let local = attr.name();
        let qualified = match attr.namespace() {
            None => local.to_string(),
            Some(XLINK_NS) => format!("xlink:{local}"),
            Some("http://www.w3.org/XML/1998/namespace") => format!("xml:{local}"),
            Some(_) => continue,
        };
        if !attribute_is_safe(name, &qualified, attr.value()) {
            continue;
        }
        let _ = write!(out, " {qualified}=\"");
        escape_attr(out, attr.value());
        out.push('"');
    }
    out.push('>');
    write_children(out, node);
    let _ = write!(out, "</{name}>");
}

fn write_children(out: &mut String, node: Node<'_, '_>) {
    for child in node.children() {
        match child.node_type() {
            NodeType::Element => write_element(out, child, false),
            NodeType::Text => escape_text(out, child.text().unwrap_or_default()),
            _ => {}
        }
    }
}

fn uses_xlink(node: Node<'_, '_>) -> bool {
    node.descendants()
        .any(|n| n.attributes().any(|a| a.namespace() == Some(XLINK_NS)))
}

/// `href` may point inside the document (`#id`) or embed a raster image; nothing else.
fn href_is_safe(value: &str) -> bool {
    let v = value.trim();
    v.starts_with('#')
        || ["png", "jpeg", "jpg", "gif", "webp"].iter().any(|t| {
            v.to_ascii_lowercase()
                .starts_with(&format!("data:image/{t};base64,"))
        })
}

/// `url(...)` references must stay inside the document.
fn urls_are_local(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(i) = rest.find("url(") {
        let inner = rest[i + 4..].trim_start_matches([' ', '"', '\'']);
        if !inner.starts_with('#') {
            return false;
        }
        rest = &rest[i + 4..];
    }
    true
}

fn css_is_safe(css: &str) -> bool {
    let lower = css.to_ascii_lowercase();
    !lower.contains("@import")
        && !lower.contains("expression(")
        && !lower.contains("javascript:")
        && !lower.contains("behavior:")
        && urls_are_local(&lower)
}

fn attribute_is_safe(element: &str, name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("on") {
        return false;
    }
    let v = value.to_ascii_lowercase();
    if v.contains("javascript:") || v.contains("vbscript:") {
        return false;
    }
    match lower.as_str() {
        "href" | "xlink:href" => {
            href_is_safe(value) && (element != "use" || value.trim().starts_with('#'))
        }
        "style" => css_is_safe(value),
        // Presentation attributes may reference paint servers, filters, masks: local only.
        _ => urls_are_local(value),
    }
}

fn size(root: Node<'_, '_>) -> (Option<u32>, Option<u32>) {
    let px = |v: Option<&str>| -> Option<u32> {
        let v = v?.trim().trim_end_matches("px");
        let n: f64 = v.parse().ok()?;
        (n >= 1.0).then(|| n.round() as u32)
    };
    let (w, h) = (px(root.attribute("width")), px(root.attribute("height")));
    if w.is_some() && h.is_some() {
        return (w, h);
    }
    let vb: Vec<f64> = root
        .attribute("viewBox")
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if vb.len() == 4 && vb[2] >= 1.0 && vb[3] >= 1.0 {
        return (Some(vb[2].round() as u32), Some(vb[3].round() as u32));
    }
    (w, h)
}

fn escape_text(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn escape_attr(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVIL: &str = r##"<?xml version="1.0"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="120" height="40" onload="alert(1)">
  <script>alert(document.cookie)</script>
  <style>@import url(https://evil.example/x.css); .a { fill: red }</style>
  <defs><linearGradient id="g"><stop offset="0" stop-color="#fff"/></linearGradient></defs>
  <a xlink:href="javascript:alert(2)"><rect width="10" height="10" fill="url(#g)" onclick="alert(3)"/></a>
  <image href="https://evil.example/track.png" width="5" height="5"/>
  <image xlink:href="data:image/png;base64,iVBORw0KGgo=" width="5" height="5"/>
  <use xlink:href="https://evil.example/sprite.svg#icon"/>
  <use href="#g"/>
  <rect style="fill: url(https://evil.example/p)" width="1" height="1"/>
  <foreignObject width="10" height="10"><div xmlns="http://www.w3.org/1999/xhtml">x</div></foreignObject>
  <text x="2" y="30" font-family="Georgia">M&amp;ssici</text>
  <circle r="4" fill="url(#g)"/>
</svg>"##;

    #[test]
    fn scripts_handlers_and_external_references_are_removed() {
        let clean = sanitize(EVIL.as_bytes()).unwrap();
        let m = &clean.markup;
        for gone in [
            "<script",
            "alert",
            "onload",
            "onclick",
            "javascript:",
            "evil.example",
            "foreignObject",
            "@import",
            "<a ",
            "DOCTYPE",
        ] {
            assert!(!m.contains(gone), "{gone} left in {m}");
        }
        for kept in [
            "<rect width=\"10\" height=\"10\" fill=\"url(#g)\">",
            "data:image/png;base64,",
            "<use href=\"#g\">",
            "M&amp;ssici",
            "<circle r=\"4\" fill=\"url(#g)\">",
            "xmlns:xlink",
        ] {
            assert!(m.contains(kept), "{kept} missing in {m}");
        }
        assert_eq!((clean.width, clean.height), (Some(120), Some(40)));
        // The result parses again.
        assert!(Document::parse(m).is_ok());
    }

    #[test]
    fn size_comes_from_the_view_box_and_non_svg_is_refused() {
        let clean = sanitize(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 150"/>"#)
            .unwrap();
        assert_eq!((clean.width, clean.height), (Some(300), Some(150)));
        assert!(sanitize(b"<html><body/></html>").is_err());
        assert!(sanitize(b"<svg").is_err());
    }
}
