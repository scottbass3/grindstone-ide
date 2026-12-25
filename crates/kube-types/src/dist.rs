//! Where NeoForge or Forge starts a mod.

use cafebabe::attributes::AnnotationElementValue;

use crate::classes::annotations;

/// Sides of a class annotated with `@Mod`, or `None` for any other class.
pub fn of(class: &[u8]) -> Option<Vec<String>> {
    let class = cafebabe::parse_class(class).ok()?;
    let (_, annotation) = annotations(&class.attributes).find(|(name, _)| name == "Mod")?;
    let is_set = |name: &str| {
        annotation.elements.iter().any(|element| {
            element.name == name
                && matches!(element.value, AnnotationElementValue::BooleanConstant(1))
        })
    };
    // Until Minecraft 1.12.
    if is_set("clientSideOnly") {
        return Some(vec!["CLIENT".into()]);
    }
    if is_set("serverSideOnly") {
        return Some(vec!["DEDICATED_SERVER".into()]);
    }
    let sides = annotation
        .elements
        .iter()
        .find(|element| element.name == "dist");
    Some(match sides.map(|element| &element.value) {
        Some(AnnotationElementValue::ArrayValue(values)) => values
            .iter()
            .filter_map(|value| match value {
                AnnotationElementValue::EnumConstant { const_name, .. } => {
                    Some(const_name.to_string())
                }
                _ => None,
            })
            .collect(),
        Some(AnnotationElementValue::EnumConstant { const_name, .. }) => {
            vec![const_name.to_string()]
        }
        _ => vec!["CLIENT".into(), "DEDICATED_SERVER".into()],
    })
}
