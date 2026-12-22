use quick_xml::Reader;
use quick_xml::events::Event;

use crate::definition::{local_name, reference_text, some};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TopologyRule {
    pub rule_id: Option<String>,
    pub name: Option<String>,
    pub rule_type: String,
    pub origin_class_id: Option<String>,
    pub origin_subtype: Option<String>,
    pub destination_class_id: Option<String>,
    pub destination_subtype: Option<String>,
    pub all_origin_subtypes: Option<String>,
    pub all_destination_subtypes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Topology {
    pub name: String,
    pub topology_id: Option<String>,
    pub cluster_tolerance: Option<String>,
    pub feature_class_names: Vec<String>,
    pub rules: Vec<TopologyRule>,
}

pub fn parse(xml: &str) -> Topology {
    let mut reader = Reader::from_str(xml);
    let mut topology = Topology::default();
    let mut elements: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut rule = TopologyRule::default();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                elements.push(local_name(e.name().as_ref()));
                text.clear();
            }
            Ok(Event::Text(e)) => text.push_str(&e.decode().unwrap_or_default()),
            Ok(Event::CData(e)) => text.push_str(&String::from_utf8_lossy(e.as_ref())),
            Ok(Event::GeneralRef(e)) => text.push_str(&reference_text(&e)),
            Ok(Event::End(_)) => {
                let Some(name) = elements.pop() else { continue };
                let parent = elements.last().map(String::as_str).unwrap_or_default();
                let value = text.trim().to_string();
                text.clear();
                match (parent, name.as_str()) {
                    ("DETopology", "Name") => topology.name = value,
                    ("DETopology", "TopologyID") => topology.topology_id = some(value),
                    ("DETopology", "ClusterTolerance") => topology.cluster_tolerance = some(value),
                    ("FeatureClassNames", "Name") => topology.feature_class_names.push(value),
                    ("TopologyRule", "RuleID") => rule.rule_id = some(value),
                    ("TopologyRule", "Name") => rule.name = some(value),
                    ("TopologyRule", "TopologyRuleType") => rule.rule_type = value,
                    ("TopologyRule", "OriginClassID") => rule.origin_class_id = some(value),
                    ("TopologyRule", "OriginSubtype") => rule.origin_subtype = some(value),
                    ("TopologyRule", "DestinationClassID") => {
                        rule.destination_class_id = some(value)
                    }
                    ("TopologyRule", "DestinationSubtype") => {
                        rule.destination_subtype = some(value)
                    }
                    ("TopologyRule", "AllOriginSubtypes") => rule.all_origin_subtypes = some(value),
                    ("TopologyRule", "AllDestinationSubtypes") => {
                        rule.all_destination_subtypes = some(value)
                    }
                    ("TopologyRules", "TopologyRule") => {
                        topology.rules.push(std::mem::take(&mut rule))
                    }
                    _ => {}
                }
            }
            // a definition verne cannot parse is reported as one it did not get
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    topology
}
