//! SMIL animation, frozen at time 0: each `<animate>`, `<set>`,
//! `<animateColor>` and `<animateTransform>` that is active at the start
//! applies its value at that moment to its target, so a static render
//! shows the animation's first frame.
//!
//! An animation is active at time 0 when its `begin` (the first entry of
//! the list; `0` when missing) is an offset of zero or less. With a
//! negative `begin`, the value is the one that far into the animation:
//! numbers interpolate between `values` (or `from`/`to`), other values are
//! taken whole. Event-based and later beginnings never apply.

use luma_dom::{Document, NodeId};

const ANIMATIONS: &[&str] = &["animate", "set", "animateColor", "animateTransform"];

/// Whether `root`'s subtree has animation elements.
pub(crate) fn has_animations(doc: &Document, root: NodeId) -> bool {
    doc.descendants(root).any(|n| {
        doc.element(n)
            .is_some_and(|e| ANIMATIONS.contains(&e.name.as_str()))
    })
}

/// Apply every animation under `root` at time 0.
pub(crate) fn apply(doc: &mut Document, root: NodeId) {
    let animations: Vec<NodeId> = doc
        .descendants(root)
        .filter(|&n| {
            doc.element(n)
                .is_some_and(|e| ANIMATIONS.contains(&e.name.as_str()))
        })
        .collect();
    for anim in animations {
        let Some(el) = doc.element(anim) else {
            continue;
        };
        let target = match el.attr("href").or_else(|| el.attr("xlink:href")) {
            Some(h) => h.trim().strip_prefix('#').and_then(|id| {
                doc.descendants(root)
                    .find(|&n| doc.element(n).is_some_and(|e| e.attr("id") == Some(id)))
            }),
            None => doc.get(anim).parent(),
        };
        let Some(target) = target.filter(|&t| doc.element(t).is_some()) else {
            continue;
        };
        let Some(begin) = begin_offset(el.attr("begin")) else {
            continue;
        };
        let name = el.name.clone();
        let Some(value) = value_at(el, -begin, name == "set") else {
            continue;
        };
        let Some(attribute) = (if name == "animateTransform" {
            Some("transform".to_owned())
        } else {
            el.attr("attributeName").map(str::to_owned)
        }) else {
            continue;
        };
        let value = if name == "animateTransform" {
            let kind = el.attr("type").unwrap_or("translate").trim().to_owned();
            if !matches!(
                kind.as_str(),
                "translate" | "scale" | "rotate" | "skewX" | "skewY"
            ) {
                continue;
            }
            let function = format!("{kind}({value})");
            let additive = el.attr("additive") == Some("sum");
            match doc.element(target).and_then(|t| t.attr("transform")) {
                Some(existing) if additive => format!("{existing} {function}"),
                _ => function,
            }
        } else {
            value
        };
        let is_property = crate::style::PROPERTIES.contains(&attribute.as_str());
        let Some(t) = doc.element_mut(target) else {
            continue;
        };
        t.set_attr(attribute.clone(), value.clone());
        // Animated values override style sheets too.
        if is_property && attribute != "transform" {
            let style = t.attr("style").unwrap_or("").to_owned();
            t.set_attr("style", format!("{style};{attribute}:{value}"));
        }
    }
}

/// The offset of a `begin` list's first entry, in seconds; `None` for
/// event or sync-based timing.
fn begin_offset(begin: Option<&str>) -> Option<f32> {
    let first = begin.unwrap_or("0").split(';').next()?.trim();
    let t = clock(first)?;
    (t <= 0.0).then_some(t)
}

/// A clock value: `5`, `2s`, `150ms`, `1min`, `0.5h`.
fn clock(s: &str) -> Option<f32> {
    let s = s.trim();
    let (num, mul) = if let Some(n) = s.strip_suffix("ms") {
        (n, 0.001)
    } else if let Some(n) = s.strip_suffix("min") {
        (n, 60.0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600.0)
    } else {
        (s, 1.0)
    };
    let v: f32 = num.trim().parse().ok()?;
    v.is_finite().then_some(v * mul)
}

/// The animation's value `elapsed` seconds after it began, if it has an
/// effect then.
fn value_at(el: &luma_dom::Element, elapsed: f32, is_set: bool) -> Option<String> {
    if is_set {
        return el.attr("to").map(str::to_owned);
    }
    let values: Vec<String> = match el.attr("values") {
        Some(v) => v
            .split(';')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        None => {
            // A `to`-only animation starts at the base value: no change.
            let from = el.attr("from")?;
            let mut v = vec![from.trim().to_owned()];
            if let Some(to) = el.attr("to") {
                v.push(to.trim().to_owned());
            }
            v
        }
    };
    if values.is_empty() {
        return None;
    }
    let dur = el.attr("dur").and_then(clock).filter(|d| *d > 0.0);
    let repeats = el.attr("repeatCount").is_some_and(|r| {
        r.trim() == "indefinite" || r.trim().parse::<f32>().is_ok_and(|n| n > 1.0)
    }) || el.attr("repeatDur").is_some();
    let progress = match dur {
        Some(d) if elapsed > 0.0 => {
            let p = elapsed / d;
            if p >= 1.0 {
                if repeats {
                    p.fract()
                } else if el.attr("fill") == Some("freeze") {
                    1.0
                } else {
                    return None;
                }
            } else {
                p
            }
        }
        _ => 0.0,
    };
    if values.len() == 1 {
        return Some(values[0].clone());
    }
    let pos = progress * (values.len() - 1) as f32;
    let i = (pos.floor() as usize).min(values.len() - 2);
    let t = pos - i as f32;
    // Numbers (and lists of them) interpolate; anything else is discrete.
    let nums = |s: &str| -> Option<Vec<f32>> {
        s.split([' ', ','])
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<f32>().ok())
            .collect()
    };
    match (nums(&values[i]), nums(&values[i + 1])) {
        (Some(a), Some(b)) if a.len() == b.len() && !a.is_empty() => Some(
            a.iter()
                .zip(&b)
                .map(|(x, y)| (x + (y - x) * t).to_string())
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => Some(if t < 0.5 {
            values[i].clone()
        } else {
            values[i + 1].clone()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_at_time_zero() {
        let doc = crate::xml::parse_xml(
            "<svg><rect id='r' width='10' height='10'>\
             <animate attributeName='width' values='20;40' dur='2s'/>\
             <animate attributeName='height' from='5' to='15' dur='2s' begin='-1s'/>\
             <set attributeName='fill' to='red' begin='click'/>\
             <animateTransform attributeName='transform' type='rotate' from='45' to='90' dur='1s'/>\
             </rect></svg>",
        )
        .unwrap();
        let mut doc = doc;
        let root = doc.children(doc.root()).next().unwrap();
        assert!(has_animations(&doc, root));
        apply(&mut doc, root);
        let r = doc
            .descendants(root)
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "rect"))
            .unwrap();
        let e = doc.element(r).unwrap();
        assert_eq!(e.attr("width"), Some("20"));
        assert_eq!(e.attr("height"), Some("10"), "halfway, begun 1s ago");
        assert_eq!(e.attr("fill"), None, "event-based: never");
        assert_eq!(e.attr("transform"), Some("rotate(45)"));
    }
}
