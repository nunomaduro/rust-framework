use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::Value;

/// The accessibility nodes of each frame, by the DOM node of its `<iframe>`, or by `None` for the page itself.
type Trees = HashMap<Option<i64>, Vec<Value>>;

/// Describe each element on a line, such as `- textbox "Email" [required]: taylor@laravel.com`.
pub(super) fn describe(trees: &Trees, root: Option<i64>) -> String {
    let mut snapshot = Snapshot {
        trees,
        lines: String::new(),
    };
    snapshot.add_tree(root, 0);

    if snapshot.lines.is_empty() {
        "(empty page)".to_owned()
    } else {
        snapshot.lines
    }
}

struct Snapshot<'a> {
    trees: &'a Trees,
    lines: String,
}

impl<'a> Snapshot<'a> {
    fn add_tree(&mut self, owner: Option<i64>, depth: usize) {
        let Some(nodes) = self.trees.get(&owner) else {
            return;
        };
        let by_id = nodes.iter().map(|node| (text(&node["nodeId"]), node)).collect();

        if let Some(root) = nodes.first() {
            self.add(&by_id, root, depth);
        }
    }

    fn add(&mut self, nodes: &HashMap<String, &'a Value>, node: &'a Value, depth: usize) {
        let role = role(node);
        let name = text(&node["name"]["value"]);
        let children: Vec<&Value> = node["childIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| nodes.get(&text(id)).copied())
            .collect();

        let is_shown = match role {
            "" | "RootWebArea" => false,
            "generic" => children.len() > 1,
            _ => true,
        };
        if is_shown {
            self.add_line(node, role, &name, depth);
        }
        let depth = depth + usize::from(is_shown);

        // Formatting such as `<b>` splits a text into several nodes...
        for siblings in children.chunk_by(|a, b| is_text(a) && is_text(b)) {
            if !is_text(siblings[0]) {
                self.add(nodes, siblings[0], depth);
                continue;
            }

            let shown: String = siblings.iter().map(|node| text(&node["name"]["value"])).collect();
            if !shown.trim().is_empty() && (siblings.len() < children.len() || shown != name) {
                self.add_line(&Value::Null, "StaticText", &shown, depth);
            }
        }

        if role == "Iframe" {
            self.add_tree(node["backendDOMNodeId"].as_i64(), depth);
        }
    }

    fn add_line(&mut self, node: &Value, role: &str, name: &str, depth: usize) {
        let _ = write!(self.lines, "{}- {role}", "  ".repeat(depth));
        if !name.is_empty() {
            let _ = write!(self.lines, " {}", Value::from(name));
        }

        let mut states = Vec::new();
        for state in ["level", "checked", "expanded", "selected", "disabled", "required"] {
            let value = node["properties"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|property| property["name"] == state)
                .map(|property| text(&property["value"]["value"]));
            match (state, value.as_deref()) {
                (_, None) | ("selected" | "disabled" | "required", Some("false")) => {}
                ("selected" | "disabled" | "required", Some(_)) => states.push(state.to_owned()),
                (_, Some(value)) => states.push(format!("{state}={value}")),
            }
        }
        if !states.is_empty() {
            let _ = write!(self.lines, " [{}]", states.join(", "));
        }

        let value = text(&node["value"]["value"]);
        if !value.is_empty() && value != name {
            let _ = write!(self.lines, ": {value}");
        }
        self.lines.push('\n');
    }
}

fn role(node: &Value) -> &str {
    match node["role"]["value"].as_str().unwrap_or_default() {
        "InlineTextBox" => "",
        _ if node["ignored"] == true => "",
        "IframePresentational" => "Iframe",
        role => role,
    }
}

fn is_text(node: &Value) -> bool {
    role(node) == "StaticText"
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}
