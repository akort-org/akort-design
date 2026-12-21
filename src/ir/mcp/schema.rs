use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PropertySchema {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub schema_type: Option<String>,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<PropertySchema>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "const", default, skip_serializing_if = "Option::is_none")]
    pub const_value: Option<String>,
}

impl PropertySchema {
    pub fn string() -> Self {
        Self {
            schema_type: Some("string".to_owned()),
            ..Self::default()
        }
    }

    pub fn integer() -> Self {
        Self {
            schema_type: Some("integer".to_owned()),
            ..Self::default()
        }
    }

    pub fn number() -> Self {
        Self {
            schema_type: Some("number".to_owned()),
            ..Self::default()
        }
    }

    pub fn boolean() -> Self {
        Self {
            schema_type: Some("boolean".to_owned()),
            ..Self::default()
        }
    }

    pub fn object() -> Self {
        Self {
            schema_type: Some("object".to_owned()),
            ..Self::default()
        }
    }

    pub fn string_array() -> Self {
        Self {
            schema_type: Some("array".to_owned()),
            items: Some(Box::new(Self::string())),
            ..Self::default()
        }
    }

    pub fn string_enum<I, S>(variants: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            schema_type: Some("string".to_owned()),
            enum_values: Some(
                variants
                    .into_iter()
                    .map(|variant| variant.as_ref().to_owned())
                    .collect(),
            ),
            ..Self::default()
        }
    }

    pub fn const_str(value: impl Into<String>) -> Self {
        Self {
            const_value: Some(value.into()),
            ..Self::default()
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        let desc = description.into();
        if !desc.is_empty() {
            self.description = Some(desc);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConditionalIf {
    pub properties: BTreeMap<String, PropertySchema>,
    pub required: Vec<String>,
}

impl ConditionalIf {
    pub fn const_field(field: impl Into<String>, value: impl Into<String>) -> Self {
        let field = field.into();
        let mut properties = BTreeMap::new();
        properties.insert(field.clone(), PropertySchema::const_str(value));
        Self {
            properties,
            required: vec![field],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConditionalThen {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, bool>,
}

impl ConditionalThen {
    pub fn is_empty(&self) -> bool {
        self.required.is_empty() && self.properties.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConditionalSchema {
    #[serde(rename = "if")]
    pub if_clause: ConditionalIf,
    #[serde(rename = "then")]
    pub then_clause: ConditionalThen,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSchema {
    #[serde(rename = "type")]
    pub schema_type: String,
    pub properties: BTreeMap<String, PropertySchema>,
    pub required: Vec<String>,
    #[serde(rename = "additionalProperties")]
    pub additional_properties: bool,
    #[serde(rename = "allOf", default, skip_serializing_if = "Vec::is_empty")]
    pub all_of: Vec<ConditionalSchema>,
}

impl Default for InputSchema {
    fn default() -> Self {
        Self {
            schema_type: "object".to_owned(),
            properties: BTreeMap::new(),
            required: Vec::new(),
            additional_properties: false,
            all_of: Vec::new(),
        }
    }
}

impl InputSchema {
    pub fn object(properties: BTreeMap<String, PropertySchema>, required: Vec<String>) -> Self {
        Self {
            schema_type: "object".to_owned(),
            properties,
            required,
            additional_properties: false,
            all_of: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: InputSchema,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolsListPayload {
    pub tools: Vec<ToolSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GroupedToolSchema {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: InputSchema,
}

impl From<GroupedToolSchema> for ToolSchema {
    fn from(grouped: GroupedToolSchema) -> Self {
        Self {
            name: grouped.name,
            description: grouped.description,
            input_schema: grouped.input_schema,
        }
    }
}
