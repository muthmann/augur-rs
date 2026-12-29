use std::collections::HashMap;

use augur_plugin_api::{
    HostActionDescriptor, HostActionScope, HostDatasetDescriptor, HostDatasetKind,
    HostViewDescriptor, HostViewKind, HostViewPlacement, HostViewRegistry,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostViewProviderKey {
    Runtime(usize),
}

#[derive(Debug, Clone)]
pub struct HostRegistryContribution {
    pub provider: HostViewProviderKey,
    pub provider_name: String,
    pub registry: HostViewRegistry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedHostDataset {
    pub descriptor: HostDatasetDescriptor,
    pub provider: HostViewProviderKey,
    pub provider_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedHostView {
    pub descriptor: HostViewDescriptor,
    pub provider: HostViewProviderKey,
    pub provider_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedHostAction {
    pub descriptor: HostActionDescriptor,
    pub provider: HostViewProviderKey,
    pub provider_name: String,
}

impl ResolvedHostAction {
    pub fn dataset_id(&self) -> Option<&str> {
        match &self.descriptor.scope {
            HostActionScope::Plugin => None,
            HostActionScope::Dataset { dataset_id }
            | HostActionScope::Row { dataset_id }
            | HostActionScope::Group { dataset_id, .. } => Some(dataset_id.as_str()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedHostViewRegistry {
    pub(super) datasets: Vec<ResolvedHostDataset>,
    pub(super) views: Vec<ResolvedHostView>,
    pub(super) actions: Vec<ResolvedHostAction>,
    pub(super) dataset_indices: HashMap<String, usize>,
    pub(super) view_indices: HashMap<String, usize>,
    pub(super) action_indices: HashMap<String, usize>,
    pub(super) warnings: Vec<String>,
}

impl ResolvedHostViewRegistry {
    pub fn datasets(&self) -> impl Iterator<Item = &ResolvedHostDataset> {
        self.datasets.iter()
    }

    pub fn views(&self) -> impl Iterator<Item = &ResolvedHostView> {
        self.views.iter()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn dataset(&self, id: &str) -> Option<&ResolvedHostDataset> {
        self.dataset_indices
            .get(id)
            .and_then(|index| self.datasets.get(*index))
    }

    pub fn view(&self, id: &str) -> Option<&ResolvedHostView> {
        self.view_indices
            .get(id)
            .and_then(|index| self.views.get(*index))
    }

    pub fn panel_views_for_provider(
        &self,
        provider: HostViewProviderKey,
    ) -> impl Iterator<Item = &ResolvedHostView> {
        self.views.iter().filter(move |view| {
            view.provider == provider
                && view.descriptor.placement == HostViewPlacement::AnalysisPanel
        })
    }

    pub fn window_views(&self) -> impl Iterator<Item = &ResolvedHostView> {
        self.views
            .iter()
            .filter(|view| view.descriptor.placement != HostViewPlacement::AnalysisPanel)
    }

    /// Views the user can choose as the picture of the main preview.
    pub fn preview_views(&self) -> impl Iterator<Item = &ResolvedHostView> {
        self.views
            .iter()
            .filter(|view| view.descriptor.placement == HostViewPlacement::Preview)
    }

    pub fn window_views_for_provider(
        &self,
        provider: HostViewProviderKey,
    ) -> impl Iterator<Item = &ResolvedHostView> {
        self.views.iter().filter(move |view| {
            view.provider == provider
                && view.descriptor.placement != HostViewPlacement::AnalysisPanel
        })
    }

    pub fn actions(&self) -> impl Iterator<Item = &ResolvedHostAction> {
        self.actions.iter()
    }
}

pub(super) fn host_view_kind_matches_dataset(
    view_kind: &HostViewKind,
    dataset_kind: &HostDatasetKind,
) -> bool {
    matches!(
        (view_kind, dataset_kind),
        (
            HostViewKind::CompactTable
                | HostViewKind::TableWindow
                | HostViewKind::Density2dFromTable { .. }
                | HostViewKind::Scatter2dFromTable { .. }
                | HostViewKind::Scatter3dFromTable { .. },
            HostDatasetKind::TableV1(_)
        ) | (
            HostViewKind::ImageWindow,
            HostDatasetKind::Image2dV1 | HostDatasetKind::RgbImage2dV1
        ) | (HostViewKind::LineSeriesWindow, HostDatasetKind::Series1dV1)
    )
}

pub(super) fn host_view_kind_label(kind: &HostViewKind) -> &'static str {
    match kind {
        HostViewKind::CompactTable => "compact table",
        HostViewKind::TableWindow => "table",
        HostViewKind::Density2dFromTable { .. } => "density",
        HostViewKind::Scatter2dFromTable { .. } => "scatter",
        HostViewKind::Scatter3dFromTable { .. } => "scatter-3d",
        HostViewKind::ImageWindow => "image",
        HostViewKind::LineSeriesWindow => "line-series",
    }
}

pub fn reset_provider_for_dataset(
    dataset: &ResolvedHostDataset,
    mut reset_runtime: impl FnMut(usize),
) {
    match dataset.provider {
        HostViewProviderKey::Runtime(index) => reset_runtime(index),
    }
}

pub fn resolve_host_view_registry(
    contributions: impl IntoIterator<Item = HostRegistryContribution>,
) -> ResolvedHostViewRegistry {
    let mut resolved = ResolvedHostViewRegistry::default();

    for contribution in contributions {
        for descriptor in contribution.registry.datasets {
            if descriptor.id.trim().is_empty() {
                resolved.warnings.push(format!(
                    "Ignoring dataset with an empty id from {}.",
                    contribution.provider_name
                ));
                continue;
            }

            if let Some(index) = resolved.dataset_indices.get(&descriptor.id).copied() {
                let current = &mut resolved.datasets[index];
                if current.descriptor == descriptor {
                    current.provider = contribution.provider;
                    current.provider_name = contribution.provider_name.clone();
                } else {
                    resolved.warnings.push(format!(
                        "Ignoring conflicting dataset id {} from {}; it does not match the earlier descriptor from {}.",
                        descriptor.id, contribution.provider_name, current.provider_name
                    ));
                }
                continue;
            }

            resolved
                .dataset_indices
                .insert(descriptor.id.clone(), resolved.datasets.len());
            resolved.datasets.push(ResolvedHostDataset {
                descriptor,
                provider: contribution.provider,
                provider_name: contribution.provider_name.clone(),
            });
        }

        for descriptor in contribution.registry.views {
            if descriptor.id.trim().is_empty() {
                resolved.warnings.push(format!(
                    "Ignoring view with an empty id from {}.",
                    contribution.provider_name
                ));
                continue;
            }

            if let Some(index) = resolved.view_indices.get(&descriptor.id).copied() {
                let current = &mut resolved.views[index];
                if current.descriptor == descriptor {
                    current.provider = contribution.provider;
                    current.provider_name = contribution.provider_name.clone();
                } else {
                    resolved.warnings.push(format!(
                        "Ignoring conflicting view id {} from {}; it does not match the earlier descriptor from {}.",
                        descriptor.id, contribution.provider_name, current.provider_name
                    ));
                }
                continue;
            }

            resolved
                .view_indices
                .insert(descriptor.id.clone(), resolved.views.len());
            resolved.views.push(ResolvedHostView {
                descriptor,
                provider: contribution.provider,
                provider_name: contribution.provider_name.clone(),
            });
        }

        for descriptor in contribution.registry.actions {
            if descriptor.id.trim().is_empty() {
                resolved.warnings.push(format!(
                    "Ignoring action with an empty id from {}.",
                    contribution.provider_name
                ));
                continue;
            }

            if let Some(index) = resolved.action_indices.get(&descriptor.id).copied() {
                let current = &mut resolved.actions[index];
                if current.descriptor == descriptor {
                    current.provider = contribution.provider;
                    current.provider_name = contribution.provider_name.clone();
                } else {
                    resolved.warnings.push(format!(
                        "Ignoring conflicting action id {} from {}; it does not match the earlier descriptor from {}.",
                        descriptor.id, contribution.provider_name, current.provider_name
                    ));
                }
                continue;
            }

            resolved
                .action_indices
                .insert(descriptor.id.clone(), resolved.actions.len());
            resolved.actions.push(ResolvedHostAction {
                descriptor,
                provider: contribution.provider,
                provider_name: contribution.provider_name.clone(),
            });
        }
    }

    let mut filtered_views = Vec::with_capacity(resolved.views.len());
    let mut filtered_indices = HashMap::new();
    for mut view in resolved.views.drain(..) {
        let Some(dataset_index) = resolved
            .dataset_indices
            .get(&view.descriptor.dataset_id)
            .copied()
        else {
            resolved.warnings.push(format!(
                "Ignoring view id {} from {} because dataset {} is not resolved.",
                view.descriptor.id, view.provider_name, view.descriptor.dataset_id
            ));
            continue;
        };

        let dataset = &resolved.datasets[dataset_index];
        if host_view_kind_matches_dataset(&view.descriptor.kind, &dataset.descriptor.kind) {
            if view.descriptor.placement == HostViewPlacement::Preview
                && dataset.descriptor.kind != HostDatasetKind::RgbImage2dV1
            {
                resolved.warnings.push(format!(
                    "View id {} from {} opens as a window only, because the main preview needs an RGB image dataset.",
                    view.descriptor.id, view.provider_name
                ));
                view.descriptor.placement = HostViewPlacement::Window;
            }
            filtered_indices.insert(view.descriptor.id.clone(), filtered_views.len());
            filtered_views.push(view);
        } else {
            resolved.warnings.push(format!(
                "Ignoring view id {} from {} because {} views do not match dataset {} ({:?}).",
                view.descriptor.id,
                view.provider_name,
                host_view_kind_label(&view.descriptor.kind),
                view.descriptor.dataset_id,
                dataset.descriptor.kind
            ));
        }
    }
    resolved.views = filtered_views;
    resolved.view_indices = filtered_indices;

    let mut filtered_actions = Vec::with_capacity(resolved.actions.len());
    let mut filtered_action_indices = HashMap::new();
    for action in resolved.actions.drain(..) {
        if let Some(dataset_id) = action.dataset_id().map(str::to_owned) {
            if !resolved.dataset_indices.contains_key(&dataset_id) {
                resolved.warnings.push(format!(
                    "Ignoring action id {} from {} because dataset {} is not resolved.",
                    action.descriptor.id, action.provider_name, dataset_id
                ));
                continue;
            }
        }
        filtered_action_indices.insert(action.descriptor.id.clone(), filtered_actions.len());
        filtered_actions.push(action);
    }
    resolved.actions = filtered_actions;
    resolved.action_indices = filtered_action_indices;

    resolved
}
