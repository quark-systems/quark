//! iPhones and iPads a quarkd notifies itself.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A phone asking for notifications. No `Debug`: the token stays out of logs.
#[derive(Clone, Deserialize, ToSchema)]
pub struct RegisterDevice {
    /// Apple's device token, in hex.
    pub push_token: String,
    /// It is one of Apple's sandbox, as a build run from Xcode gets.
    #[serde(default)]
    pub sandbox: bool,
    /// The device's X25519 public key, base64url: what is sent is sealed to it.
    pub public_key: String,
    /// What to call the device.
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RegisteredDevice {
    /// Absent when this quarkd sends no notifications.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Whether this quarkd sends notifications.
    pub notifications: bool,
}

/// A device this quarkd notifies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NotifiedDevice {
    pub id: String,
    pub name: String,
    pub registered_at: String,
    /// When its app last registered.
    pub seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NotifiedDevices {
    pub devices: Vec<NotifiedDevice>,
}
