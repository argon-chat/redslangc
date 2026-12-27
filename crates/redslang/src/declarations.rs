//! Complete the graph only after cached and newly compiled modules have been joined.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Definition {
    // A prototype and its definition share a linkage name.
    digests: BTreeSet<String>,
    references: BTreeSet<String>,
    nominal_type: bool,
}

type Graph = BTreeMap<String, Definition>;
type Extensions = BTreeMap<String, BTreeSet<String>>;

fn index(list: &mut [Value], graph: &mut Graph, extensions: &mut Extensions) {
    let mut scopes = vec![String::new()];
    let mut inner = false;
    for decl in list {
        if decl.is_null() {
            scopes.pop();
            inner = false;
            continue;
        }
        // The first child of a generic shares its enclosing scope.
        let scope = &scopes[scopes.len() - 1 - usize::from(inner)];
        let name = decl["name"].as_str().unwrap_or_default();
        let full = if scope.is_empty() || decl["kind"] == "extension" {
            name.to_owned()
        } else {
            format!("{scope}.{name}")
        };
        decl["fullName"] = Value::from(full.as_str());
        if let Some(id) = decl["id"].as_str().map(str::to_owned) {
            let node = graph.entry(id.clone()).or_default();
            node.nominal_type |= matches!(
                decl["kind"].as_str(),
                Some("struct" | "class" | "enum" | "interface")
            );
            let fields = decl.as_object_mut().unwrap();
            if let Some(Value::String(target)) = fields.shift_remove("extensionTarget") {
                extensions.entry(target).or_default().insert(id);
            }
            if let Some(Value::String(digest)) = fields.shift_remove("digest") {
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
        inner = decl["kind"] == "generic";
        if decl["children"] == true {
            scopes.push(full);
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

// Keep the declaration tree flat through decoding, annotation and drop. Only
// the public JSON has nested children, with no call frame per namespace.
fn write_module(
    out: &mut String,
    module: &mut Value,
    graph: &Graph,
    hashes: &BTreeMap<&str, String>,
) {
    let mut list = module
        .as_object_mut()
        .unwrap()
        .shift_remove("declarations")
        .unwrap();
    write!(out, "{module}").unwrap();
    out.pop();
    out.push_str(",\"declarations\":[");
    let mut first = true;
    for decl in list.as_array_mut().unwrap() {
        if decl.is_null() {
            out.push_str("]}");
            first = false;
            continue;
        }
        if !first {
            out.push(',');
        }
        if let Some(id) = decl["id"].as_str() {
            let node = &graph[id];
            decl["fingerprint"] = Value::from(hashes[id].as_str());
            decl["references"] =
                Value::Array(node.references.iter().cloned().map(Value::String).collect());
        }
        let children = decl
            .as_object_mut()
            .unwrap()
            .shift_remove("children")
            .is_some();
        write!(out, "{decl}").unwrap();
        if children {
            out.pop();
            out.push_str(",\"children\":[");
        }
        first = children;
    }
    out.push_str("]}");
}

pub(crate) fn resolve(json: &str) -> Result<String, crate::Error> {
    let mut output: Value = serde_json::from_str(json).map_err(|e| crate::Error::Slang {
        call: "declaration reflection",
        code: -1,
        message: e.to_string(),
    })?;
    let modules = output["modules"].as_array_mut().unwrap();
    let mut graph = Graph::new();
    let mut extensions = Extensions::new();
    for module in &mut *modules {
        index(
            module["declarations"].as_array_mut().unwrap(),
            &mut graph,
            &mut extensions,
        );
    }
    // Compiler-generated helpers and built-ins have no user declaration.
    let ids: BTreeSet<_> = graph.keys().cloned().collect();
    for (id, node) in &mut graph {
        node.references.retain(|id| ids.contains(id));
        // A generic call may dispatch through an inferred witness, without a
        // DeclRefExpr for the selected method. Include all loaded extensions
        // of its receiver, even when the receiver came from the module cache.
        if node.nominal_type {
            for target in [id.as_str(), ""] {
                if let Some(items) = extensions.get(target) {
                    node.references.extend(items.iter().cloned());
                }
            }
        }
    }
    let hashes = fingerprints(&graph);
    let mut out = String::with_capacity(json.len());
    out.push_str("{\"modules\":[");
    for (i, module) in modules.iter_mut().enumerate() {
        if i != 0 {
            out.push(',');
        }
        write_module(&mut out, module, &graph, &hashes);
    }
    out.push_str("]}");
    Ok(out)
}
