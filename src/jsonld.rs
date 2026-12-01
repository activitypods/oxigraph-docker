use oxigraph::model::vocab::{rdf, xsd};
use oxigraph::model::{NamedOrBlankNode, Term, Triple};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// JSON-LD shaped like Jena's output, which SemApps relies on: a single node object, or a `@graph`
/// if there are several subjects, and `@type` for `rdf:type`. Oxigraph's serializer keeps `rdf:type`
/// as a regular property, which JSON-LD processors don't turn back into `@type`.
pub fn serialize<E>(triples: impl Iterator<Item = Result<Triple, E>>) -> Result<Vec<u8>, E> {
    let mut nodes: Vec<Map<String, Value>> = Vec::new();
    let mut index = HashMap::new();
    for triple in triples {
        let triple = triple?;
        let id = node_id(&triple.subject);
        let position = *index.entry(id.clone()).or_insert_with(|| {
            let mut node = Map::new();
            node.insert("@id".into(), Value::String(id));
            nodes.push(node);
            nodes.len() - 1
        });
        let node = &mut nodes[position];
        let (key, value) = match &triple.object {
            Term::NamedNode(o) if triple.predicate == rdf::TYPE => {
                ("@type".to_owned(), Value::String(o.as_str().to_owned()))
            }
            Term::BlankNode(o) if triple.predicate == rdf::TYPE => {
                ("@type".to_owned(), Value::String(format!("_:{}", o.as_str())))
            }
            object => (triple.predicate.into_string(), object_value(object)),
        };
        if let Value::Array(values) = node.entry(key).or_insert_with(|| Value::Array(Vec::new())) {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    let mut nodes = nodes.into_iter().map(compact_node).collect::<Vec<_>>();
    let mut document = if nodes.len() == 1 {
        nodes.pop().unwrap_or_default()
    } else {
        let mut document = Map::new();
        if !nodes.is_empty() {
            document.insert("@graph".into(), Value::Array(nodes.into_iter().map(Value::Object).collect()));
        }
        document
    };
    // SemApps detects empty results by the presence of @context alone, as returned by Jena
    document.insert("@context".into(), Value::Object(Map::new()));
    Ok(serde_json::to_vec(&document).unwrap_or_default())
}

/// Same output as a compaction with an empty context: no array for single values, and plain strings
fn compact_node(node: Map<String, Value>) -> Map<String, Value> {
    node.into_iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Array(values) => {
                    let mut values = values
                        .into_iter()
                        .map(|v| match v {
                            Value::Object(mut o) if o.len() == 1 && o.contains_key("@value") => {
                                o.remove("@value").unwrap_or_default()
                            }
                            v => v,
                        })
                        .collect::<Vec<_>>();
                    if values.len() == 1 {
                        values.pop().unwrap_or_default()
                    } else {
                        Value::Array(values)
                    }
                }
                v => v,
            };
            (key, value)
        })
        .collect()
}

fn node_id(node: &NamedOrBlankNode) -> String {
    match node {
        NamedOrBlankNode::NamedNode(n) => n.as_str().to_owned(),
        NamedOrBlankNode::BlankNode(b) => format!("_:{}", b.as_str()),
    }
}

fn object_value(term: &Term) -> Value {
    match term {
        Term::NamedNode(n) => json!({ "@id": n.as_str() }),
        Term::BlankNode(b) => json!({ "@id": format!("_:{}", b.as_str()) }),
        Term::Literal(l) => {
            if let Some(language) = l.language() {
                json!({ "@value": l.value(), "@language": language })
            } else if l.datatype() == xsd::STRING {
                json!({ "@value": l.value() })
            } else if let Some(value) = native_value(l.value(), l.datatype().as_str()) {
                json!({ "@value": value })
            } else {
                json!({ "@value": l.value(), "@type": l.datatype().as_str() })
            }
        }
        #[allow(unreachable_patterns)]
        _ => Value::Null,
    }
}

/// Booleans and numbers as JSON values, like Jena (JSON-LD `useNativeTypes`)
fn native_value(value: &str, datatype: &str) -> Option<Value> {
    match datatype {
        "http://www.w3.org/2001/XMLSchema#boolean" => match value {
            "true" | "1" => Some(Value::Bool(true)),
            "false" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        "http://www.w3.org/2001/XMLSchema#integer" => value.parse::<i64>().ok().map(Value::from),
        "http://www.w3.org/2001/XMLSchema#double" => value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(Value::from),
        _ => None,
    }
}
