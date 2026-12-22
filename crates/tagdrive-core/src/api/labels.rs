//! Label wire types.

use serde::{Deserialize, Serialize};

use crate::ids::LabelId;

/// Full state of a label as returned by label endpoints and carried by change events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LabelSnapshot {
    pub id: LabelId,
    /// Stored (NFC) name; unique per user by name key.
    pub name: String,
    /// Optional `#rrggbb` color.
    pub color: Option<String>,
    pub created_at: i64,
}

/// `POST /labels` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateLabel {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

/// `PATCH /labels/{id}` body. Absent fields are kept; `"color": null` clears the color.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UpdateLabel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub color: Option<Option<String>>,
}

/// `PUT /nodes/{id}/labels` body: the complete new label set of the node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetLabels {
    pub labels: Vec<LabelId>,
}

/// Label view mode (`GET /labels/view?mode=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LabelViewMode {
    /// Nodes carrying every requested label (default).
    #[default]
    All,
    /// Nodes carrying at least one requested label.
    Any,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_label_color_absent_vs_null() {
        let v: UpdateLabel = serde_json::from_str("{}").unwrap();
        assert_eq!(v.color, None);
        let v: UpdateLabel = serde_json::from_str(r#"{"color":null}"#).unwrap();
        assert_eq!(v.color, Some(None));
        let v: UpdateLabel = serde_json::from_str(r##"{"color":"#ff0000"}"##).unwrap();
        assert_eq!(v.color, Some(Some("#ff0000".into())));
    }
}
