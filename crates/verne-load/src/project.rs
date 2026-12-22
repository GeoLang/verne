use ptolemy_arcade::FeatureSetName;
use verne_core::sidecar::{NewDataset, Sidecar};

use crate::LoadError;

pub(crate) fn rules_reading_other_datasets(sidecar: &Sidecar) -> Result<Vec<String>, LoadError> {
    let mut found = Vec::new();
    for plan in &sidecar.datasets {
        for rule in &plan.attribute_rules {
            let program = ptolemy_arcade::parse(&rule.expression).map_err(|error| {
                LoadError::BadExpression {
                    dataset: plan.dataset.name.clone(),
                    rule: rule.name.clone(),
                    message: error.to_string(),
                }
            })?;
            for name in program.feature_set_names() {
                let read = match name {
                    FeatureSetName::Literal(title) if names_dataset(&title, &plan.dataset) => {
                        continue;
                    }
                    FeatureSetName::Literal(title) => sidecar
                        .datasets
                        .iter()
                        .map(|other| &other.dataset)
                        .find(|other| names_dataset(&title, other))
                        .map_or(title, |other| other.name.clone()),
                    FeatureSetName::NotLiteral => "a dataset named when the rule runs".to_string(),
                };
                found.push(format!(
                    "rule \"{}\" of {} reads {read}",
                    rule.name, plan.dataset.name
                ));
            }
        }
    }
    Ok(found)
}

fn names_dataset(title: &str, dataset: &NewDataset) -> bool {
    let id_in_braces = |text: &str| -> Option<uuid::Uuid> {
        uuid::Uuid::parse_str(text.strip_prefix('{')?.strip_suffix('}')?).ok()
    };
    match id_in_braces(title) {
        Some(id) => dataset
            .source_catalog_id
            .as_deref()
            .is_some_and(|catalog_id| uuid::Uuid::parse_str(catalog_id).ok() == Some(id)),
        None => title == dataset.name,
    }
}
