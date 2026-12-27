//! Complete the graph only after cached and newly compiled modules have been joined.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Definition {
    // A prototype and its definition share a linkage name.
    digests: BTreeSet<String>,
    references: BTreeSet<String>,
}

type Graph = BTreeMap<String, Definition>;

fn index(list: &mut [Value], scope: &str, graph: &mut Graph) {
    for decl in list {
        let name = decl["name"].as_str().unwrap_or_default();
        let full = if scope.is_empty() || decl["kind"] == "extension" {
            name.to_owned()
        } else {
            format!("{scope}.{name}")
        };
        decl["fullName"] = Value::from(full.as_str());
        if let Some(id) = decl["id"].as_str() {
            let node = graph.entry(id.to_owned()).or_default();
            if let Some(Value::String(digest)) = decl.as_object_mut().unwrap().remove("digest") {
                node.digests.insert(digest);
            }
            if let Some(references) = decl["references"].as_array() {
                node.references.extend(
                    references
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned),
                );
            }
        }
        let generic = decl["kind"] == "generic";
        if let Some(children) = decl.get_mut("children").and_then(Value::as_array_mut) {
            // The first child of a generic is its inner definition. Remaining
            // children (e.g. value parameters) live inside the generic's scope.
            if generic && !children.is_empty() {
                index(&mut children[..1], scope, graph);
                index(&mut children[1..], &full, graph);
            } else {
                index(children, &full, graph);
            }
        }
    }
}

fn feed(hash: &mut Sha256, text: &str) {
    hash.update((text.len() as u64).to_le_bytes());
    hash.update(text.as_bytes());
}

// Kosaraju's algorithm, starting with the reverse graph. The second pass then
// visits each strongly connected component after all its external dependencies.
// Neither deep chains nor cycles need recursion or repeated transitive walks.
fn fingerprints(graph: &Graph) -> BTreeMap<&str, String> {
    let mut users = BTreeMap::<&str, Vec<&str>>::new();
    for (id, node) in graph {
        for target in &node.references {
            users.entry(target).or_default().push(id);
        }
    }

    let mut visited = BTreeSet::new();
    let mut order = Vec::new();
    for root in graph.keys() {
        let mut stack = vec![(root.as_str(), false)];
        while let Some((id, exit)) = stack.pop() {
            if exit {
                order.push(id);
            } else if visited.insert(id) {
                stack.push((id, true));
                if let Some(next) = users.get(id) {
                    stack.extend(next.iter().map(|&user| (user, false)));
                }
            }
        }
    }

    let mut result = BTreeMap::<&str, String>::new();
    for root in order.into_iter().rev() {
        if !visited.contains(root) {
            continue;
        }
        let mut members = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if visited.remove(id) {
                members.insert(id);
                stack.extend(graph[id].references.iter().map(String::as_str));
            }
        }

        // Hash internal edges by ID and external edges by ID and fingerprint.
        let mut component = Sha256::new();
        for &id in &members {
            let node = &graph[id];
            feed(&mut component, id);
            component.update((node.digests.len() as u64).to_le_bytes());
            for digest in &node.digests {
                feed(&mut component, digest);
            }
            component.update((node.references.len() as u64).to_le_bytes());
            for target in &node.references {
                feed(&mut component, target);
                let fingerprint = result.get(target.as_str()).map_or("", String::as_str);
                feed(&mut component, fingerprint);
            }
        }
        for id in members {
            let mut hash = component.clone();
            feed(&mut hash, id);
            result.insert(id, format!("{:x}", hash.finalize()));
        }
    }
    result
}

fn annotate(list: &mut [Value], graph: &Graph, hashes: &BTreeMap<&str, String>) {
    for decl in list {
        if let Some(id) = decl["id"].as_str() {
            let node = &graph[id];
            decl["fingerprint"] = Value::from(hashes[id].as_str());
            decl["references"] =
                Value::Array(node.references.iter().cloned().map(Value::String).collect());
        }
        if let Some(children) = decl.get_mut("children").and_then(Value::as_array_mut) {
            annotate(children, graph, hashes);
        }
    }
}

pub(crate) fn resolve(json: &str) -> Result<String, crate::Error> {
    let mut output: Value = serde_json::from_str(json).map_err(|e| crate::Error::Slang {
        call: "declaration reflection",
        code: -1,
        message: e.to_string(),
    })?;
    let modules = output["modules"].as_array_mut().unwrap();
    let mut graph = Graph::new();
    for module in &mut *modules {
        index(
            module["declarations"].as_array_mut().unwrap(),
            "",
            &mut graph,
        );
    }
    // Compiler-generated helpers and built-ins have no user declaration.
    let ids: BTreeSet<_> = graph.keys().cloned().collect();
    for node in graph.values_mut() {
        node.references.retain(|id| ids.contains(id));
    }
    let hashes = fingerprints(&graph);
    for module in modules {
        annotate(
            module["declarations"].as_array_mut().unwrap(),
            &graph,
            &hashes,
        );
    }
    Ok(output.to_string())
}
