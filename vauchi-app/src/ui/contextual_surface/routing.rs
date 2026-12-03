// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::{Command, ContextBar, Event, SurfaceId};

use super::{ContextualSurface, ContextualSurfaceError, ContextualSurfaceRoute};
use crate::ui::UserAction;

impl ContextualSurface {
    pub fn context_bar(&self) -> &ContextBar {
        &self.bar
    }

    /// The overlay of `kind` this surface's bar opens, as its launcher
    /// would present it now; `None` when the bar no longer offers it.
    ///
    /// Gated with the sole caller in `ui::app_engine`, which the
    /// no-default-features build compiles out.
    #[cfg(feature = "network-rustls")]
    pub(crate) fn overlay(
        &self,
        kind: vauchi_core::OverlayKind,
    ) -> Option<&vauchi_core::OverlaySpec> {
        match kind {
            vauchi_core::OverlayKind::Navigation => self
                .bar
                .navigation
                .as_ref()
                .map(|_| &self.navigation_overlay),
            vauchi_core::OverlayKind::ActionMenu => {
                self.bar.secondary.as_ref().map(|_| &self.secondary_overlay)
            }
            vauchi_core::OverlayKind::Information => self.information_overlay.as_ref(),
        }
    }

    /// The persistent navigation command for this surface — a shell that
    /// renders a bottom bar or sidebar needs it whenever the context bar is
    /// (re)installed, not only when `initial_commands` runs the whole
    /// batch. `AppEngine::surface_commands` calls this directly because it
    /// sources `SetContextBar` from `ContextualActionCoordinator` (which
    /// owns Undo substitution), not from `initial_commands` below.
    pub fn navigation_command(&self) -> Command {
        Command::SetNavigation {
            surface_id: self.surface_id.clone(),
            revision: self.revision,
            navigation: self.navigation_spec.clone(),
        }
    }

    pub fn initial_commands(&self) -> Vec<Command> {
        vec![
            Command::SetContextBar {
                surface_id: self.surface_id.clone(),
                revision: self.revision,
                bar: Box::new(self.bar.clone()),
            },
            self.navigation_command(),
        ]
    }

    pub fn handle_event(
        &self,
        event: Event,
    ) -> Result<ContextualSurfaceRoute, ContextualSurfaceError> {
        match event {
            Event::BackRequested { surface_id } => {
                self.ensure_surface(&surface_id)?;
                Ok(ContextualSurfaceRoute::UserAction(UserAction::NavigateBack))
            }
            Event::ActionActivated {
                surface_id,
                interaction_id,
            } => {
                self.ensure_surface(&surface_id)?;
                if self.back_interaction_id.as_ref() == Some(&interaction_id) {
                    Ok(ContextualSurfaceRoute::UserAction(UserAction::NavigateBack))
                } else if self.navigation_interaction_id.as_ref() == Some(&interaction_id) {
                    Ok(ContextualSurfaceRoute::Commands(vec![
                        Command::PresentOverlay {
                            surface_id: self.surface_id.clone(),
                            revision: self.revision,
                            overlay: self.navigation_overlay.clone(),
                        },
                    ]))
                } else if self.secondary_interaction_id.as_ref() == Some(&interaction_id) {
                    Ok(ContextualSurfaceRoute::Commands(vec![
                        Command::PresentOverlay {
                            surface_id: self.surface_id.clone(),
                            revision: self.revision,
                            overlay: self.secondary_overlay.clone(),
                        },
                    ]))
                } else if self.info_interaction_id.as_ref() == Some(&interaction_id)
                    && let Some(overlay) = &self.information_overlay
                {
                    Ok(ContextualSurfaceRoute::Commands(vec![
                        Command::PresentOverlay {
                            surface_id: self.surface_id.clone(),
                            revision: self.revision,
                            overlay: overlay.clone(),
                        },
                    ]))
                } else {
                    self.routes.get(&interaction_id).cloned().map_or_else(
                        || {
                            Err(ContextualSurfaceError::UnknownInteraction(
                                interaction_id.as_str().to_owned(),
                            ))
                        },
                        |action| Ok(ContextualSurfaceRoute::UserAction(action)),
                    )
                }
            }
            Event::OverlayDismissed { surface_id, .. } => {
                self.ensure_surface(&surface_id)?;
                Ok(ContextualSurfaceRoute::Commands(Vec::new()))
            }
            _ => Err(ContextualSurfaceError::UnsupportedEvent),
        }
    }

    fn ensure_surface(&self, surface_id: &SurfaceId) -> Result<(), ContextualSurfaceError> {
        if surface_id == &self.surface_id {
            Ok(())
        } else {
            Err(ContextualSurfaceError::SurfaceMismatch)
        }
    }
}
