use clap::ValueEnum;
use serde_json::Value;

use crate::client::CliError;
use tabled::{settings::Style, Table, Tabled};

#[derive(Debug, Clone, Default, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Table,
    Json,
    Yaml,
}

impl OutputFormat {
    pub fn is_machine(&self) -> bool {
        matches!(self, OutputFormat::Json | OutputFormat::Yaml)
    }
}

#[derive(Tabled)]
struct GenericRow {
    #[tabled(rename = "KEY")]
    key: String,
    #[tabled(rename = "VALUE")]
    value: String,
}

pub fn print_json(value: &Value) -> Result<(), CliError> {
    let rendered = serde_json::to_string_pretty(value)
        .map_err(|e| CliError::Parse(format!("failed to serialize JSON: {e}")))?;
    println!("{rendered}");
    Ok(())
}

/// Serialize a value as a real YAML document using the workspace's
/// `serde-saphyr` serializer.
pub fn render_yaml(value: &Value) -> Result<String, String> {
    serde_saphyr::to_string(value).map_err(|e| format!("failed to serialize YAML: {e}"))
}

/// Print a value in the selected output format. Serialization failures are
/// returned to the caller so the process exits non-zero instead of printing
/// an empty or partial document.
pub fn print_value(value: &Value, format: &OutputFormat) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => print_json(value),
        OutputFormat::Yaml => {
            let yaml = render_yaml(value).map_err(CliError::Parse)?;
            println!("{}", yaml.trim_end_matches('\n'));
            Ok(())
        }
        OutputFormat::Table => {
            if let Some(obj) = value.as_object() {
                let rows: Vec<GenericRow> = obj
                    .iter()
                    .map(|(k, v)| GenericRow {
                        key: k.clone(),
                        value: format_value(v),
                    })
                    .collect();
                let table = Table::new(rows).with(Style::modern()).to_string();
                println!("{table}");
                Ok(())
            } else {
                print_json(value)
            }
        }
    }
}

pub fn print_list(
    items: &[Value],
    columns: &[&str],
    format: &OutputFormat,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => print_json(&Value::Array(items.to_vec())),
        OutputFormat::Yaml => {
            let value = Value::Array(items.to_vec());
            let yaml = render_yaml(&value).map_err(CliError::Parse)?;
            println!("{}", yaml.trim_end_matches('\n'));
            Ok(())
        }
        OutputFormat::Table => {
            print_table(items, columns);
            Ok(())
        }
    }
}

/// Print a human/status line. With `--output json|yaml`, status goes to
/// stderr so stdout contains only the machine-readable document.
pub fn print_status(format: &OutputFormat, message: impl AsRef<str>) {
    if format.is_machine() {
        eprintln!("{}", message.as_ref());
    } else {
        println!("{}", message.as_ref());
    }
}

fn print_table(items: &[Value], columns: &[&str]) {
    if items.is_empty() {
        println!("No items found.");
        return;
    }

    // Build header
    let header: Vec<String> = columns.iter().map(|c| c.to_uppercase()).collect();

    // Build rows
    let mut rows: Vec<Vec<String>> = Vec::new();
    for item in items {
        let row: Vec<String> = columns
            .iter()
            .map(|col| {
                item.get(*col)
                    .map(format_value)
                    .unwrap_or_else(|| "-".to_string())
            })
            .collect();
        rows.push(row);
    }

    // Calculate column widths
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            if cell.len() > widths[i] {
                widths[i] = cell.len();
            }
        }
    }

    // Print header
    let header_str: Vec<String> = header
        .iter()
        .enumerate()
        .map(|(i, h)| format!("{:<width$}", h, width = widths[i]))
        .collect();
    println!("{}", header_str.join("  "));

    // Print separator
    let sep: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
    println!("{}", sep.join("  "));

    // Print rows
    for row in &rows {
        let row_str: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{:<width$}", cell, width = widths[i]))
            .collect();
        println!("{}", row_str.join("  "));
    }
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "-".to_string(),
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn yaml_is_real_yaml_and_quotes_ambiguous_scalars() {
        let value = json!({
            "name": "vm: one",
            "flag": "yes",
            "nested": {"a": [1, 2, {"b": "true"}]},
            "null": null,
        });
        let yaml = render_yaml(&value).expect("yaml renders");
        let parsed: Value = serde_saphyr::from_str(&yaml).expect("yaml parses back");
        assert_eq!(parsed, value, "yaml: {yaml}");
    }

    #[test]
    fn list_yaml_is_one_document() {
        let items = vec![json!({"vm_id": "vm-1"}), json!({"vm_id": "vm-2"})];
        let value = Value::Array(items.clone());
        let yaml = render_yaml(&value).expect("list yaml renders");
        assert_eq!(yaml.matches("---").count(), 0, "yaml: {yaml}");
        let parsed: Value = serde_saphyr::from_str(&yaml).expect("yaml parses back");
        assert_eq!(parsed, Value::Array(items));
    }

    #[test]
    fn machine_formats_route_status_to_stderr() {
        assert!(OutputFormat::Json.is_machine());
        assert!(OutputFormat::Yaml.is_machine());
        assert!(!OutputFormat::Table.is_machine());
    }
}
