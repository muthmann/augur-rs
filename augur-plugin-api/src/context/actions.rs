use serde::{Deserialize, Serialize};

use crate::SettingsSchema;

/// Declarative descriptor for a plugin-owned action the host should offer
/// alongside a plugin panel, dataset, or selected row/group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostActionDescriptor {
    pub id: String,
    pub title: String,
    pub scope: HostActionScope,
    /// Optional [`SettingsSchema`] used to drive the action parameter modal.
    /// When absent, the host triggers the action directly (or with a confirm
    /// dialog when scoped to a selection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_schema: Option<SettingsSchema>,
}

/// When an action applies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostActionScope {
    Plugin,
    Dataset {
        dataset_id: String,
    },
    Row {
        dataset_id: String,
    },
    Group {
        dataset_id: String,
        group_column: String,
    },
}

/// Concrete scope passed to [`Plugin::on_action`](crate::Plugin::on_action).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionScopePayload {
    Plugin,
    Dataset {
        dataset_id: String,
    },
    Row {
        dataset_id: String,
        row_id: String,
    },
    Group {
        dataset_id: String,
        group_column: String,
        group_value: String,
        #[serde(default)]
        row_ids: Vec<String>,
    },
}

/// Direct action request delivered to [`Plugin::on_action`](crate::Plugin::on_action).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginActionRequest {
    pub request_id: u64,
    pub action_id: String,
    pub scope: ActionScopePayload,
    #[serde(default)]
    pub params: serde_json::Value,
}
