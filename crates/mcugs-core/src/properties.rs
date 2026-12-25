use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::CoreResult;

#[derive(Debug, Clone)]
enum PropLine {
    Raw(String),
    KeyValue {
        key: String,
        separator: String,
        value: String,
    },
}

/// Lossless `server.properties` document preserving comments, blank lines, and key ordering.
#[derive(Debug, Clone, Default)]
pub struct ServerProperties {
    lines: Vec<PropLine>,
}

impl ServerProperties {
    pub fn load(path: &Path) -> CoreResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(path)?;
        Ok(Self::parse(&content))
    }

    pub fn parse(content: &str) -> Self {
        let mut lines = Vec::new();
        for raw in content.lines() {
            let trimmed = raw.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                lines.push(PropLine::Raw(raw.to_string()));
                continue;
            }
            if let Some(eq_idx) = raw.find('=') {
                let key = raw[..eq_idx].trim().to_string();
                let val = raw[eq_idx + 1..].to_string();
                lines.push(PropLine::KeyValue {
                    key,
                    separator: "=".to_string(),
                    value: val,
                });
            } else {
                lines.push(PropLine::Raw(raw.to_string()));
            }
        }
        Self { lines }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| match l {
            PropLine::KeyValue { key: k, value, .. } if k == key => Some(value.as_str()),
            _ => None,
        })
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        for line in &mut self.lines {
            if let PropLine::KeyValue {
                key: k, value: v, ..
            } = line
                && *k == key
            {
                *v = value;
                return;
            }
        }
        self.lines.push(PropLine::KeyValue {
            key,
            separator: "=".to_string(),
            value,
        });
    }

    pub fn to_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for line in &self.lines {
            if let PropLine::KeyValue { key, value, .. } = line {
                map.insert(key.clone(), value.clone());
            }
        }
        map
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                PropLine::Raw(raw) => {
                    out.push_str(raw);
                    out.push('\n');
                }
                PropLine::KeyValue {
                    key,
                    separator,
                    value,
                } => {
                    out.push_str(key);
                    out.push_str(separator);
                    out.push_str(value);
                    out.push('\n');
                }
            }
        }
        out
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.render())?;
        Ok(())
    }
}

/// Read configured `server-port` from `<workdir>/server.properties` (defaults to 25565).
pub fn read_server_port(workdir: &Path) -> u16 {
    ServerProperties::load(&workdir.join("server.properties"))
        .ok()
        .and_then(|p| p.get("server-port").and_then(|v| v.trim().parse().ok()))
        .unwrap_or(25565)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lossless_properties_roundtrip() {
        let original = "\
# Minecraft server properties
# Thu Dec 25 12:00:00 CST 2026
online-mode=true

server-port=25565
motd=A Minecraft Server
";
        let mut props = ServerProperties::parse(original);
        assert_eq!(props.get("online-mode"), Some("true"));
        assert_eq!(props.get("server-port"), Some("25565"));

        props.set("online-mode", "false");
        props.set("max-players", "50");

        let rendered = props.render();
        let expected = "\
# Minecraft server properties
# Thu Dec 25 12:00:00 CST 2026
online-mode=false

server-port=25565
motd=A Minecraft Server
max-players=50
";
        assert_eq!(rendered, expected);
    }
}
