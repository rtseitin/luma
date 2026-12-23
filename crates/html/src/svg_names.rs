//! Case adjustment for SVG names.
//!
//! The tokenizer lowercases every tag and attribute name, as HTML requires,
//! but SVG is case-sensitive: `viewBox`, not `viewbox`. The tree builder
//! restores the SVG spellings for elements in SVG content using the tables
//! from the HTML Standard:
//! [SVG tag names][tags] and [adjust SVG attributes][attrs].
//!
//! [tags]: https://html.spec.whatwg.org/multipage/parsing.html#parsing-main-inforeign
//! [attrs]: https://html.spec.whatwg.org/multipage/parsing.html#adjust-svg-attributes

/// The SVG spelling of a lowercased element name, if it has capitals.
pub(crate) fn svg_tag_name(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "altglyph" => "altGlyph",
        "altglyphdef" => "altGlyphDef",
        "altglyphitem" => "altGlyphItem",
        "animatecolor" => "animateColor",
        "animatemotion" => "animateMotion",
        "animatetransform" => "animateTransform",
        "clippath" => "clipPath",
        "feblend" => "feBlend",
        "fecolormatrix" => "feColorMatrix",
        "fecomponenttransfer" => "feComponentTransfer",
        "fecomposite" => "feComposite",
        "feconvolvematrix" => "feConvolveMatrix",
        "fediffuselighting" => "feDiffuseLighting",
        "fedisplacementmap" => "feDisplacementMap",
        "fedistantlight" => "feDistantLight",
        "fedropshadow" => "feDropShadow",
        "feflood" => "feFlood",
        "fefunca" => "feFuncA",
        "fefuncb" => "feFuncB",
        "fefuncg" => "feFuncG",
        "fefuncr" => "feFuncR",
        "fegaussianblur" => "feGaussianBlur",
        "feimage" => "feImage",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "femorphology" => "feMorphology",
        "feoffset" => "feOffset",
        "fepointlight" => "fePointLight",
        "fespecularlighting" => "feSpecularLighting",
        "fespotlight" => "feSpotLight",
        "fetile" => "feTile",
        "feturbulence" => "feTurbulence",
        "foreignobject" => "foreignObject",
        "glyphref" => "glyphRef",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "textpath" => "textPath",
        _ => return None,
    })
}

/// The SVG spelling of a lowercased attribute name, if it has capitals.
pub(crate) fn svg_attr_name(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "attributename" => "attributeName",
        "attributetype" => "attributeType",
        "basefrequency" => "baseFrequency",
        "baseprofile" => "baseProfile",
        "calcmode" => "calcMode",
        "clippathunits" => "clipPathUnits",
        "diffuseconstant" => "diffuseConstant",
        "edgemode" => "edgeMode",
        "filterunits" => "filterUnits",
        "glyphref" => "glyphRef",
        "gradienttransform" => "gradientTransform",
        "gradientunits" => "gradientUnits",
        "kernelmatrix" => "kernelMatrix",
        "kernelunitlength" => "kernelUnitLength",
        "keypoints" => "keyPoints",
        "keysplines" => "keySplines",
        "keytimes" => "keyTimes",
        "lengthadjust" => "lengthAdjust",
        "limitingconeangle" => "limitingConeAngle",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "markerwidth" => "markerWidth",
        "maskcontentunits" => "maskContentUnits",
        "maskunits" => "maskUnits",
        "numoctaves" => "numOctaves",
        "pathlength" => "pathLength",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "patternunits" => "patternUnits",
        "pointsatx" => "pointsAtX",
        "pointsaty" => "pointsAtY",
        "pointsatz" => "pointsAtZ",
        "preservealpha" => "preserveAlpha",
        "preserveaspectratio" => "preserveAspectRatio",
        "primitiveunits" => "primitiveUnits",
        "refx" => "refX",
        "refy" => "refY",
        "repeatcount" => "repeatCount",
        "repeatdur" => "repeatDur",
        "requiredextensions" => "requiredExtensions",
        "requiredfeatures" => "requiredFeatures",
        "specularconstant" => "specularConstant",
        "specularexponent" => "specularExponent",
        "spreadmethod" => "spreadMethod",
        "startoffset" => "startOffset",
        "stddeviation" => "stdDeviation",
        "stitchtiles" => "stitchTiles",
        "surfacescale" => "surfaceScale",
        "systemlanguage" => "systemLanguage",
        "tablevalues" => "tableValues",
        "targetx" => "targetX",
        "targety" => "targetY",
        "textlength" => "textLength",
        "viewbox" => "viewBox",
        "viewtarget" => "viewTarget",
        "xchannelselector" => "xChannelSelector",
        "ychannelselector" => "yChannelSelector",
        "zoomandpan" => "zoomAndPan",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use crate::parse;

    fn element<'a>(doc: &'a luma_dom::Document, name: &str) -> &'a luma_dom::Element {
        doc.descendants(doc.root())
            .find_map(|id| doc.element(id).filter(|e| e.name == name))
            .unwrap_or_else(|| panic!("no <{name}> in\n{}", doc.dump()))
    }

    #[test]
    fn svg_names_keep_their_case() {
        let doc = parse(
            "<svg viewBox='0 0 1 1' preserveAspectRatio=none>\
             <defs><linearGradient id=g gradientUnits=userSpaceOnUse></linearGradient>\
             <clipPath id=c clipPathUnits=objectBoundingBox><rect/></clipPath></defs>\
             <path d='M0 0'/></svg><p>after",
        );
        let svg = element(&doc, "svg");
        assert_eq!(svg.attr("viewBox"), Some("0 0 1 1"));
        assert_eq!(svg.attr("preserveAspectRatio"), Some("none"));
        assert_eq!(
            element(&doc, "linearGradient").attr("gradientUnits"),
            Some("userSpaceOnUse")
        );
        assert_eq!(
            element(&doc, "clipPath").attr("clipPathUnits"),
            Some("objectBoundingBox")
        );
        // Mixed-case end tags still close their elements, and parsing
        // returns to HTML afterwards.
        let p = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.name == "p"))
            .unwrap();
        let parent = doc.get(p).parent().unwrap();
        assert_eq!(doc.element(parent).unwrap().name, "body");
    }

    #[test]
    fn html_elements_stay_lowercase() {
        let doc = parse("<div viewBox=1><clipPath></clipPath></div>");
        assert_eq!(element(&doc, "div").attr("viewbox"), Some("1"));
        element(&doc, "clippath");
    }

    #[test]
    fn foreign_object_content_is_html() {
        let doc = parse("<svg><foreignObject><div viewBox=1></div></foreignObject></svg>");
        element(&doc, "foreignObject");
        assert_eq!(element(&doc, "div").attr("viewbox"), Some("1"));
    }

    #[test]
    fn math_is_not_adjusted() {
        let doc = parse("<math><clippath viewbox=1></clippath></math>");
        assert_eq!(element(&doc, "clippath").attr("viewbox"), Some("1"));
    }
}
