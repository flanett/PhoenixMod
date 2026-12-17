use axum::Router;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoServerBuilder;
use hyper_util::service::TowerToHyperService;
use rcgen::{
    date_time_ymd, BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};

pub struct CertAuthority {
    ca_cert: Certificate,
    ca_key: KeyPair,
    cache: Mutex<HashMap<String, Arc<ServerConfig>>>,
    certified_keys: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

#[derive(Debug)]
struct SniResolver(Arc<CertAuthority>);

impl std::fmt::Debug for CertAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertAuthority").finish()
    }
}

impl ResolvesServerCert for SniResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = client_hello.server_name().unwrap_or("discord.com");
        Some(self.0.certified_key_for_host(host))
    }
}

fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.serial_number = Some(SerialNumber::from(0x50484F454E4958u64));
    params.not_before = date_time_ymd(2026, 1, 1);
    params.not_after = date_time_ymd(2036, 1, 1);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "PhoenixMod Local Root CA");
    dn.push(DnType::OrganizationName, "PhoenixMod");
    params.distinguished_name = dn;
    params
}

impl CertAuthority {
    pub fn load_or_create(certs_dir: &Path) -> Arc<Self> {
        fs::create_dir_all(certs_dir).expect("failed to create certs dir");
        let key_path = certs_dir.join("ca_key.pem");
        let cert_path = certs_dir.join("ca_cert.pem");
        let bundle_path = certs_dir.join("ca-bundle.pem");

        let ca_key = if key_path.exists() {
            let key_pem = fs::read_to_string(&key_path).expect("read ca_key.pem");
            KeyPair::from_pem(&key_pem).expect("parse ca_key.pem")
        } else {
            let key = KeyPair::generate().expect("generate CA keypair");
            fs::write(&key_path, key.serialize_pem()).expect("write ca_key.pem");
            info!("Generated new local CA key in {}", certs_dir.display());
            key
        };

        let ca_cert = ca_params().self_signed(&ca_key).expect("self-sign CA");
        let ca_pem = ca_cert.pem();
        fs::write(&cert_path, &ca_pem).expect("write ca_cert.pem");

        write_ca_bundle(&bundle_path, &ca_pem);

        Arc::new(Self {
            ca_cert,
            ca_key,
            cache: Mutex::new(HashMap::new()),
            certified_keys: Mutex::new(HashMap::new()),
        })
    }

    pub fn certified_key_for_host(&self, host: &str) -> Arc<CertifiedKey> {
        {
            let guard = self.certified_keys.lock().unwrap();
            if let Some(ck) = guard.get(host) {
                return ck.clone();
            }
        }

        let mut params = CertificateParams::new(vec![host.to_string()]).expect("cert params");
        params.subject_alt_names = vec![SanType::DnsName(host.try_into().expect("valid dns"))];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        params.distinguished_name = dn;

        let leaf_key = KeyPair::generate().expect("generate leaf key");
        let leaf_cert = params
            .signed_by(&leaf_key, &self.ca_cert, &self.ca_key)
            .expect("sign leaf cert");

        let cert_chain = vec![
            CertificateDer::from(leaf_cert.der().to_vec()),
            CertificateDer::from(self.ca_cert.der().to_vec()),
        ];
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        let signing_key = rustls::crypto::ring::sign::any_supported_type(&key_der)
            .expect("ring signing key");
        let ck = Arc::new(CertifiedKey::new(cert_chain, signing_key));
        self.certified_keys
            .lock()
            .unwrap()
            .insert(host.to_string(), ck.clone());
        ck
    }

    pub fn sni_server_config(self: &Arc<Self>) -> Arc<ServerConfig> {
        #[allow(deprecated)]
        let mut cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SniResolver(self.clone())));
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    }

    pub fn server_config_for_host(&self, host: &str) -> Arc<ServerConfig> {
        {
            let guard = self.cache.lock().unwrap();
            if let Some(cfg) = guard.get(host) {
                return cfg.clone();
            }
        }

        let mut params = CertificateParams::new(vec![host.to_string()]).expect("cert params");
        params.subject_alt_names = vec![SanType::DnsName(host.try_into().expect("valid dns"))];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        params.distinguished_name = dn;

        let leaf_key = KeyPair::generate().expect("generate leaf key");
        let leaf_cert = params
            .signed_by(&leaf_key, &self.ca_cert, &self.ca_key)
            .expect("sign leaf cert");

        let cert_chain = vec![
            CertificateDer::from(leaf_cert.der().to_vec()),
            CertificateDer::from(self.ca_cert.der().to_vec()),
        ];
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));

        #[allow(deprecated)]
        let mut cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(cert_chain, key_der)
            .expect("build rustls ServerConfig");
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

        let arc = Arc::new(cfg);
        self.cache.lock().unwrap().insert(host.to_string(), arc.clone());
        arc
    }
}

fn write_ca_bundle(bundle_path: &Path, local_ca_pem: &str) {
    let mut out = String::new();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        out.push_str("-----BEGIN CERTIFICATE-----\n");
        let b64 = B64.encode(cert.as_ref());
        for chunk in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
            out.push('\n');
        }
        out.push_str("-----END CERTIFICATE-----\n");
    }
    out.push_str(local_ca_pem);
    if !local_ca_pem.ends_with('\n') {
        out.push('\n');
    }
    fs::write(bundle_path, out).expect("write ca-bundle.pem");
    info!("Wrote SSL_CERT_FILE bundle -> {}", bundle_path.display());
}

fn should_intercept(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "discord.com"
        || h == "ptb.discord.com"
        || h == "canary.discord.com"
        || h == "gateway.discord.gg"
        || h == "gateway-us-east1-b.discord.gg"
        || h.ends_with(".gateway.discord.gg")
}

pub async fn connect_via_http_proxy(
    proxy_url: &str,
    target_host: &str,
    target_port: u16,
) -> std::io::Result<TcpStream> {
    let stripped = proxy_url
        .trim()
        .strip_prefix("http://")
        .or_else(|| proxy_url.trim().strip_prefix("https://"))
        .unwrap_or(proxy_url.trim())
        .trim_end_matches('/');

    let mut stream = TcpStream::connect(stripped).await?;
    let req = format!(
        "CONNECT {0}:{1} HTTP/1.1\r\nHost: {0}:{1}\r\nProxy-Connection: Keep-Alive\r\n\r\n",
        target_host, target_port
    );
    stream.write_all(req.as_bytes()).await?;

    let mut resp = Vec::with_capacity(256);
    let mut buf = [0u8; 256];
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "upstream proxy closed during CONNECT",
            ));
        }
        resp.extend_from_slice(&buf[..n]);
        if resp.windows(4).any(|w| w == b"\r\n\r\n") || resp.len() > 4096 {
            break;
        }
    }

    let first_line = String::from_utf8_lossy(&resp)
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    if !first_line.contains(" 200") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("upstream proxy CONNECT rejected: {}", first_line),
        ));
    }
    Ok(stream)
}

pub async fn serve_connection(
    mut stream: TcpStream,
    ca: Arc<CertAuthority>,
    router: Router,
    upstream_proxy: Arc<String>,
) {
    let _ = stream.set_nodelay(true);
    let mut peek_buf = [0u8; 8];
    let n = match stream.peek(&mut peek_buf).await {
        Ok(n) if n > 0 => n,
        _ => return,
    };

    // Direct TLS ClientHello (0x16 0x03) — hosts + port 443 transparent MITM
    if peek_buf[0] == 0x16 {
        let acceptor = TlsAcceptor::from(ca.sni_server_config());
        match acceptor.accept(stream).await {
            Ok(tls_stream) => {
                let svc = TowerToHyperService::new(router);
                if let Err(e) = AutoServerBuilder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(TokioIo::new(tls_stream), svc)
                    .await
                {
                    debug!("Direct TLS connection ended: {}", e);
                }
            }
            Err(e) => warn!("Direct TLS accept failed: {}", e),
        }
        return;
    }

    if peek_buf[..n].starts_with(b"CONNECT ") {
        let mut req_buf = Vec::with_capacity(512);
        let mut tmp = [0u8; 512];
        loop {
            match stream.read(&mut tmp).await {
                Ok(0) => return,
                Ok(read_n) => {
                    req_buf.extend_from_slice(&tmp[..read_n]);
                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n") || req_buf.len() > 8192 {
                        break;
                    }
                }
                Err(_) => return,
            }
        }

        let header_str = String::from_utf8_lossy(&req_buf);
        let first_line = header_str.lines().next().unwrap_or("");
        let target = first_line.split_whitespace().nth(1).unwrap_or("");
        let (host, port) = match target.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().unwrap_or(443)),
            None => (target, 443),
        };

        if host.is_empty() {
            return;
        }

        if stream
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }

        if should_intercept(host) {
            debug!("MITM intercept -> {}:{}", host, port);
            let acceptor = TlsAcceptor::from(ca.server_config_for_host(host));
            match acceptor.accept(stream).await {
                Ok(tls_stream) => {
                    let svc = TowerToHyperService::new(router);
                    if let Err(e) = AutoServerBuilder::new(TokioExecutor::new())
                        .serve_connection_with_upgrades(TokioIo::new(tls_stream), svc)
                        .await
                    {
                        debug!("HTTPS connection ended ({}): {}", host, e);
                    }
                }
                Err(e) => warn!("TLS accept failed for {}: {}", host, e),
            }
        } else {
            debug!("MITM passthrough -> {}:{}", host, port);
            let upstream_res = if !upstream_proxy.trim().is_empty() {
                connect_via_http_proxy(&upstream_proxy, host, port).await
            } else {
                TcpStream::connect((host, port)).await
            };
            match upstream_res {
                Ok(mut upstream) => {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                }
                Err(e) => error!("Passthrough connect failed ({}:{}): {}", host, port, e),
            }
        }
    } else if !upstream_proxy.trim().is_empty() {
        // Plain HTTP proxy request (e.g. from browsers using WinINET): forward raw TCP to upstream proxy
        let stripped = upstream_proxy
            .trim()
            .strip_prefix("http://")
            .or_else(|| upstream_proxy.trim().strip_prefix("https://"))
            .unwrap_or(upstream_proxy.trim())
            .trim_end_matches('/');
        if let Ok(mut upstream) = TcpStream::connect(stripped).await {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        }
    } else {
        let svc = TowerToHyperService::new(router);
        if let Err(e) = AutoServerBuilder::new(TokioExecutor::new())
            .serve_connection_with_upgrades(TokioIo::new(stream), svc)
            .await
        {
            debug!("HTTP connection ended: {}", e);
        }
    }
}
