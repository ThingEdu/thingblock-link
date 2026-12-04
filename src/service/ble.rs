//! The BLE service: the only module that names `btleplug` types; callers see plain data or
//! opaque wrappers.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use btleplug::api::{
    Central, CentralEvent, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::{Stream, StreamExt};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{Error, Result};

const PERMISSION_DENIED: &str = "Bluetooth permission was denied: allow ThingBlock under System \
                                 Settings > Privacy & Security > Bluetooth";

/// Whether the user (or a policy) has refused Bluetooth to this app. Only macOS asks.
#[cfg(target_os = "macos")]
fn permission_refused() -> bool {
    use objc2_core_bluetooth::{CBManager, CBManagerAuthorization};
    // SAFETY: a class method with no arguments that reads the app's current authorization.
    let status = unsafe { CBManager::authorization_class() };
    status == CBManagerAuthorization::Denied || status == CBManagerAuthorization::Restricted
}

#[cfg(not(target_os = "macos"))]
fn permission_refused() -> bool {
    false
}

fn refuse_if(refused: bool) -> Result<()> {
    if refused {
        return Err(Error::Ble(PERMISSION_DENIED.into()));
    }
    Ok(())
}

/// Opens the BLE radio on first use. Creating the platform manager is what makes macOS ask for
/// Bluetooth permission, so it waits for the first BLE request instead of running at startup:
/// someone who only compiles and flashes over USB is never asked.
pub struct BleHandle {
    radio: OnceCell<Option<Arc<BleService>>>,
}

impl BleHandle {
    pub fn new() -> Self {
        Self {
            radio: OnceCell::new(),
        }
    }

    /// The radio, opened by the first call. `Ok(None)` means this machine has no BLE radio; `Err`
    /// says why the radio could not be opened (on macOS, usually a Bluetooth permission the user
    /// refused) so the caller can pass the reason on to the editor. A failure is not cached, so
    /// the next request retries (the user may have granted permission meanwhile).
    pub async fn get(&self) -> Result<Option<Arc<BleService>>> {
        // The radio opened before the user answered the permission box stays open after a
        // refusal and then just never reports anything, so the refusal is checked every time.
        refuse_if(permission_refused())?;
        self.get_with(BleService::discover).await
    }

    async fn get_with<F, Fut>(&self, discover: F) -> Result<Option<Arc<BleService>>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<BleService>>>,
    {
        let opened = self
            .radio
            .get_or_try_init(|| async {
                match discover().await {
                    Ok(Some(ble)) => Ok(Some(Arc::new(ble))),
                    Ok(None) => {
                        info!("no BLE adapter found; BLE disabled");
                        Ok(None)
                    }
                    Err(e) => {
                        warn!(error = %e, "BLE adapter unavailable; BLE disabled");
                        Err(e)
                    }
                }
            })
            .await;
        opened.cloned()
    }
}

impl Default for BleHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// The app-wide BLE radio, shared by every session.
pub struct BleService {
    adapter: Adapter,
    /// Every peripheral seen by `scan`, keyed by string id, for `connect` to look up.
    discovered: Mutex<HashMap<String, Peripheral>>,
    /// Generation of the current scan; `release_scan` stops the adapter only for this one.
    scan_generation: AsyncMutex<u64>,
}

/// A scan hit sent to the browser; `id` is the string `connect` expects back.
#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub name: Option<String>,
    pub rssi: Option<i16>,
}

/// A live connection to one peripheral. Cheap to clone.
#[derive(Clone)]
pub struct Conn {
    peripheral: Peripheral,
}

/// One notification; `characteristic` is the emitting characteristic's UUID as a string.
pub struct Notification {
    pub characteristic: String,
    pub data: Vec<u8>,
}

impl BleService {
    /// Opens the first Bluetooth adapter. `Ok(None)` means no BLE radio; only adapter-subsystem
    /// failures are `Err`.
    pub async fn discover() -> Result<Option<BleService>> {
        let manager = Manager::new().await.map_err(|e| match e {
            btleplug::Error::PermissionDenied => Error::Ble(PERMISSION_DENIED.into()),
            e => e.into(),
        })?;
        let mut adapters = manager.adapters().await?;
        if adapters.is_empty() {
            return Ok(None);
        }
        let adapter = adapters.remove(0);
        Ok(Some(BleService {
            adapter,
            discovered: Mutex::new(HashMap::new()),
            scan_generation: AsyncMutex::new(0),
        }))
    }

    /// Starts a scan, returning its generation (for `release_scan`) and an owned stream of
    /// matching devices, each cached for `connect`.
    pub async fn scan(
        self: Arc<Self>,
        services: Vec<Uuid>,
        name_prefix: Option<String>,
    ) -> Result<(u64, impl Stream<Item = Device> + 'static)> {
        let filter_services = services.clone();
        // Stop any running scan first under the lock, so a restart never races the old scan's
        // teardown into an adapter-level "already scanning" error.
        let generation = {
            let mut current = self.scan_generation.lock().await;
            *current += 1;
            let _ = self.adapter.stop_scan().await;
            self.adapter.start_scan(ScanFilter { services }).await?;
            *current
        };
        let events = self.adapter.events().await?;

        Ok((
            generation,
            events.filter_map(move |event| {
                let this = self.clone();
                let name_prefix = name_prefix.clone();
                let filter_services = filter_services.clone();
                async move {
                    let id = match event {
                        CentralEvent::DeviceDiscovered(id) | CentralEvent::DeviceUpdated(id) => id,
                        _ => return None,
                    };
                    // A peripheral that briefly fails to resolve (stale advertisement) is
                    // skipped rather than failing the whole stream.
                    let peripheral = this.adapter.peripheral(&id).await.ok()?;
                    let props = peripheral.properties().await.ok()??;
                    // Re-check the filter: BlueZ replays cached devices on `events()`
                    // regardless of the scan filter, which would leak unrelated devices.
                    if !matches_services(&props.services, &filter_services) {
                        return None;
                    }
                    if let Some(prefix) = &name_prefix {
                        let matches = props
                            .local_name
                            .as_deref()
                            .is_some_and(|name| name.starts_with(prefix.as_str()));
                        if !matches {
                            return None;
                        }
                    }

                    let key = id.to_string();
                    this.discovered
                        .lock()
                        .expect("discovered mutex")
                        .insert(key.clone(), peripheral);
                    Some(Device {
                        id: key,
                        name: props.local_name,
                        rssi: props.rssi,
                    })
                }
            }),
        ))
    }

    /// Stops the scan started under `generation` if it is still current; a stale generation is
    /// a no-op.
    pub async fn release_scan(&self, generation: u64) -> Result<()> {
        let current = self.scan_generation.lock().await;
        if *current == generation {
            self.adapter.stop_scan().await?;
        }
        Ok(())
    }

    /// Streams ids of peripherals that disconnect unexpectedly. Runs alongside a concurrent scan
    /// without either stream missing events.
    pub async fn disconnect_events(&self) -> Result<impl Stream<Item = String> + Send + 'static> {
        let events = self.adapter.events().await?;
        Ok(events.filter_map(|event| async move {
            match event {
                CentralEvent::DeviceDisconnected(id) => Some(id.to_string()),
                _ => None,
            }
        }))
    }

    /// Connects to a peripheral from a prior scan and discovers its services.
    pub async fn connect(&self, id: &str) -> Result<Conn> {
        let peripheral = {
            let discovered = self.discovered.lock().expect("discovered mutex");
            discovered.get(id).cloned()
        }
        .ok_or_else(|| {
            Error::Ble(format!(
                "device {id} was not discovered via scan; connect requires a live scan result"
            ))
        })?;

        peripheral.connect().await?;
        peripheral.discover_services().await?;
        Ok(Conn { peripheral })
    }
}

impl Conn {
    /// Writes `data` to a characteristic identified by service + characteristic UUID.
    pub async fn write(
        &self,
        service: Uuid,
        char: Uuid,
        data: &[u8],
        with_response: bool,
    ) -> Result<()> {
        let characteristic = self.find_characteristic(service, char)?;
        let write_type = if with_response {
            WriteType::WithResponse
        } else {
            WriteType::WithoutResponse
        };
        self.peripheral
            .write(&characteristic, data, write_type)
            .await?;
        Ok(())
    }

    pub async fn read(&self, service: Uuid, char: Uuid) -> Result<Vec<u8>> {
        let characteristic = self.find_characteristic(service, char)?;
        Ok(self.peripheral.read(&characteristic).await?)
    }

    /// Enables notify/indicate for a characteristic.
    pub async fn subscribe(&self, service: Uuid, char: Uuid) -> Result<()> {
        let characteristic = self.find_characteristic(service, char)?;
        self.peripheral.subscribe(&characteristic).await?;
        Ok(())
    }

    /// Disables notify/indicate for a characteristic.
    pub async fn unsubscribe(&self, service: Uuid, char: Uuid) -> Result<()> {
        let characteristic = self.find_characteristic(service, char)?;
        self.peripheral.unsubscribe(&characteristic).await?;
        Ok(())
    }

    /// One owned, `'static` stream of every notification on this connection.
    pub async fn notifications(&self) -> Result<impl Stream<Item = Notification> + Send + 'static> {
        let stream = self.peripheral.notifications().await?;
        Ok(stream.map(|notification| Notification {
            characteristic: notification.uuid.to_string(),
            data: notification.value,
        }))
    }

    pub async fn disconnect(&self) -> Result<()> {
        self.peripheral.disconnect().await?;
        Ok(())
    }

    /// Finds the `btleplug` characteristic for a `(service, char)` pair. Relies on
    /// `BleService::connect` having run `discover_services`.
    fn find_characteristic(&self, service: Uuid, char: Uuid) -> Result<Characteristic> {
        self.peripheral
            .characteristics()
            .into_iter()
            .find(|c| c.service_uuid == service && c.uuid == char)
            .ok_or_else(|| {
                Error::Ble(format!(
                    "characteristic {char} on service {service} not found on this peripheral"
                ))
            })
    }
}

/// Whether a device's advertised `services` satisfy a scan filter, mirroring `ScanFilter`
/// semantics: an empty filter matches everything, else at least one UUID must overlap.
pub fn matches_services(advertised: &[Uuid], filter: &[Uuid]) -> bool {
    filter.is_empty() || filter.iter().any(|uuid| advertised.contains(uuid))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn radio_is_not_opened_until_first_request() {
        let opened = AtomicUsize::new(0);
        let handle = BleHandle::new();
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "constructing opens nothing"
        );

        let none = || async {
            opened.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        };
        assert!(handle.get_with(none).await.unwrap().is_none());
        assert!(handle.get_with(none).await.unwrap().is_none());
        assert_eq!(opened.load(Ordering::SeqCst), 1, "no radio is remembered");
    }

    #[tokio::test]
    async fn failed_open_is_retried_on_next_request() {
        let attempts = AtomicUsize::new(0);
        let handle = BleHandle::new();
        let failing = || async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err(Error::Ble("permission denied".into()))
        };
        assert!(handle.get_with(failing).await.is_err());
        assert!(handle.get_with(failing).await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_refused_permission_is_an_error_that_says_how_to_fix_it() {
        assert!(refuse_if(false).is_ok());
        let error = refuse_if(true).unwrap_err().to_string();
        assert!(error.contains("System Settings"), "{error}");
    }

    #[tokio::test]
    async fn failed_open_reports_why() {
        let handle = BleHandle::new();
        let denied = || async { Err(Error::Ble("permission denied".into())) };
        let Err(error) = handle.get_with(denied).await else {
            panic!("a failed open must be an error, not a missing radio");
        };
        assert!(error.to_string().contains("permission denied"), "{error}");
    }
}
