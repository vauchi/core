// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device Capability and Transport Readiness Module
//!
//! Provides static hardware capability inventory (`DeviceCapabilities`)
//! and runtime transport readiness (`TransportReadiness`) used to determine
//! which exchange modes are available.
//!
//! ## Invariant
//!
//! QR display is always available regardless of device capabilities.
//! At least one exchange method is always available.

pub mod readiness;
pub mod types;

pub use readiness::{PermissionState, RequirementReadiness, TransportReadiness};
pub use types::{BiometricType, DeviceCapabilities, Platform};
