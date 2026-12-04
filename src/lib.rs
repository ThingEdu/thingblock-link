//! Core of the local tray helper (`thingblock-link`): a translating proxy from the WS envelope
//! to arduino-cli gRPC.

// Scaffolding: some modules are milestone stubs whose items aren't used yet. Remove this once
// every component is wired together and its items are actually used.
#![allow(dead_code)]

pub mod error;
pub mod utils;

pub mod gateway;
pub mod service;

use std::path::PathBuf;
use std::sync::Arc;

use crate::{
    error::Result,
    gateway::{Gateway, GatewayContext, GatewayType},
    service::{
        arduino::ArduinoService,
        ble::BleHandle,
        thingblock::{ThingblockService, resource::ResourceRoot},
    },
};

/// Configuration for ThingblockLink,
///
/// `resource_root`: path to `thingblock-resource` directory
/// `arduino_cli`: optional path to the Arduino CLI executable
/// `config_dir`: path to the directory containing the arduino-cli.yaml config file
pub struct LinkConfig {
    pub resource_root: PathBuf,
    pub arduino_cli: Option<PathBuf>,
    pub config_dir: PathBuf,
}

pub struct ThingblockLink {
    context: GatewayContext,
    gateway: Gateway,
}

impl ThingblockLink {
    pub async fn new(gateway_type: GatewayType, config: LinkConfig) -> Result<Self> {
        let thingblock = Arc::new(ThingblockService::new(ResourceRoot::new(
            &config.resource_root,
        )?));

        let arduino = Arc::new(
            ArduinoService::start_with(config.arduino_cli, Some(config.config_dir)).await?,
        );

        // The radio opens on the first BLE request, not here (see `BleHandle`).
        let ble = Arc::new(BleHandle::new());

        Ok(Self {
            context: GatewayContext {
                arduino,
                ble,
                thingblock,
            },
            gateway: Gateway::new(gateway_type),
        })
    }

    pub fn arduino(&self) -> Arc<ArduinoService> {
        self.context.arduino.clone()
    }

    pub async fn serve(&self) -> Result<()> {
        self.gateway.serve(self.context.clone()).await
    }
}
