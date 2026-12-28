use std::{path::Path, sync::{Arc, Mutex}, time::Instant};

use crate::{services::{pwa_auth::{Code, CodeError, Codes}, pwa_device::Devices}, storage::Store};
use super::door::PairRefusal;

/// Pairing state for the browser gateway. It is not connected to the listener yet.
pub(crate) struct Gateway {
    devices: Arc<Devices>,
    store: Arc<Mutex<Store>>,
    codes: Codes,
    presented: Arc<Mutex<Vec<u8>>>,
    core_addrs: Vec<String>,
}

impl Gateway {
    pub(crate) fn new(state_dir: &Path, presented: Arc<Mutex<Vec<u8>>>, core_addrs: Vec<String>)
        -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            devices: Arc::new(Devices::new(state_dir)?),
            store: Arc::new(Mutex::new(Store::open(state_dir.join("core.db"))?)),
            codes: Codes::default(), presented, core_addrs,
        })
    }

    pub(crate) fn new_code(&self) -> Result<Code, getrandom::Error> {
        self.codes.create(Instant::now())
    }

    pub(crate) async fn pair(&self, code: &str, name: &str) -> Result<String, PairRefusal> {
        self.codes.take(code, Instant::now()).map_err(|error| match error {
            CodeError::NoCode => PairRefusal::NoCode,
            CodeError::Expired => PairRefusal::Expired,
            CodeError::Wrong => PairRefusal::WrongCode,
            CodeError::TooMany => PairRefusal::TooMany,
        })?;
        let devices = self.devices.clone();
        let store = self.store.clone();
        let presented = self.presented.lock().map_err(|_| PairRefusal::Busy)?.clone();
        let addrs = self.core_addrs.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            devices.pair(&store, &presented, &addrs, &name, crate::daemon::serve::now())
                .map(|paired| paired.session.to_string()).map_err(|_| PairRefusal::Busy)
        }).await.map_err(|_| PairRefusal::Busy)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{init, server_cert, serve};
    use std::time::Duration;

    #[tokio::test]
    async fn pair_code_creates_a_real_device_and_session() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&state, &["127.0.0.1".into()], now).unwrap();
        let leaf = server_cert::load(&state).unwrap().der;
        let server = serve::start_with_server_cert_clock(
            serve::Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            Arc::new(move || now), Duration::from_secs(60),
        ).await.unwrap();
        let gateway = Gateway::new(&state, Arc::new(Mutex::new(leaf)),
            vec![server.local_addr.to_string()]).unwrap();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::NoCode));
        let code = gateway.new_code().unwrap().to_string();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::WrongCode));
        let token = gateway.pair(&code, "phone").await.unwrap();
        assert_eq!(gateway.pair(&code, "phone").await, Err(PairRefusal::NoCode));
        let store = gateway.store.lock().unwrap();
        let session = crate::services::pwa_auth::resolve(&store, &token, now).unwrap().unwrap();
        let node = store.get_node(&session.node_id).unwrap();
        assert_eq!(node.role, crate::storage::Role::Control);
        assert_eq!(node.display_name, "phone");
        assert!(state.join("pwa/devices").join(&session.node_id).is_dir());
        drop(store);
        server.shutdown().await;
    }
}
