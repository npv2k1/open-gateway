use super::*;
use russh::{
    client,
    keys::{decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
};
use tokio::sync::oneshot;

pub(super) struct Verifier {
    expected: Option<String>,
    observed: Option<oneshot::Sender<String>>,
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let trusted = self.expected.as_ref() == Some(&fingerprint);
        if let Some(tx) = self.observed.take() {
            let _ = tx.send(fingerprint);
        }
        Ok(trusted)
    }
}

pub(super) type Session = client::Handle<Verifier>;

async fn handshake(
    host: &ComputeHost,
    observed: oneshot::Sender<String>,
) -> Result<Session, russh::Error> {
    let config = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    };
    client::connect(
        Arc::new(config),
        (host.host.as_str(), host.port),
        Verifier {
            expected: host.fingerprint.clone(),
            observed: Some(observed),
        },
    )
    .await
}

// Discovery never authenticates or persists a key. Only an explicit admin edit pins it.
pub(crate) async fn discover(host: &ComputeHost) -> Option<String> {
    let (tx, mut rx) = oneshot::channel();
    let _ = timeout(CONNECT_TIMEOUT, handshake(host, tx)).await;
    rx.try_recv().ok()
}

pub(super) async fn connect(host: &ComputeHost, secret: HostSecret) -> Result<Session, Status> {
    let (tx, mut rx) = oneshot::channel();
    let mut session = handshake(host, tx).await.map_err(|_| {
        if rx
            .try_recv()
            .is_ok_and(|seen| host.fingerprint.as_ref() != Some(&seen))
        {
            Status::FingerprintMismatch
        } else {
            Status::Disconnected
        }
    })?;
    let auth = match host.auth {
        HostAuth::Password => {
            session
                .authenticate_password(&host.user, secret.password.ok_or(Status::MissingSecret)?)
                .await
        }
        HostAuth::Key => {
            let key = tokio::task::spawn_blocking(move || {
                decode_secret_key(
                    secret.private_key.as_deref().unwrap_or_default(),
                    secret.passphrase.as_deref().filter(|s| !s.is_empty()),
                )
            })
            .await
            .map_err(|_| Status::InvalidSecret)?
            .map_err(|_| Status::InvalidSecret)?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|_| Status::Disconnected)?
                .flatten();
            session
                .authenticate_publickey(&host.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
        }
    };
    if !auth.map_err(|_| Status::Disconnected)?.success() {
        return Err(Status::AuthFailed);
    }
    Ok(session)
}
