use std::{
    fs::{self, DirBuilder, File},
    io::{ErrorKind, Write},
    net::IpAddr,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType,
    SerialNumber, date_time_ymd,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use x509_parser::pem::parse_x509_pem;

const CA_NAME: &str = "k1ss build CA";
const CA_CERT: &str = "ca.pem";
const CA_KEY: &str = "ca.key";
const CREDENTIALS: &str = "registry-credentials.json";
const CA_VALIDITY: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);
const LEAF_VALIDITY: Duration = Duration::from_secs(2 * 365 * 24 * 60 * 60);
const CLOCK_SKEW: Duration = Duration::from_secs(60 * 60);
// The passwords are 256-bit random values, so the work factor adds no protection
// against guessing while the registry pays it on every authenticated request.
const BCRYPT_COST: u32 = 6;

/// The internal certificate authority that signs the registry and BuildKit certificates.
pub(crate) struct Authority {
    issuer: Certificate,
    key: KeyPair,
    ca_pem: String,
}

pub(crate) enum San {
    Ip(IpAddr),
    Dns(String),
}

pub(crate) struct Issued {
    pub(crate) cert_pem: String,
    pub(crate) key_pem: String,
}

impl Authority {
    /// Loads the CA from `directory`, creating its key and certificate on first use.
    pub(crate) fn load_or_create(directory: &Path) -> Result<Self> {
        create_private_dir(directory)?;
        let key = load_or_create_key(&directory.join(CA_KEY))?;
        let cert_path = directory.join(CA_CERT);
        let issuer = ca_params()?.self_signed(&key)?;
        let ca_pem = match fs::read_to_string(&cert_path) {
            Ok(pem) => {
                ensure_matches_key(&pem, &key)?;
                pem
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let pem = issuer.pem();
                write_atomically(directory, &cert_path, pem.as_bytes(), false)?;
                pem
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            issuer,
            key,
            ca_pem,
        })
    }

    pub(crate) fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    /// Issues a leaf certificate with a fresh P-256 key. `client` selects the
    /// clientAuth extended key usage, otherwise the certificate is for a TLS server.
    pub(crate) fn issue(&self, name: &str, sans: &[San], client: bool) -> Result<Issued> {
        ensure!(!name.is_empty(), "A certificate needs a common name");
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name(name);
        params.subject_alt_names = sans
            .iter()
            .map(|san| {
                Ok(match san {
                    San::Ip(address) => SanType::IpAddress(*address),
                    San::Dns(name) => SanType::DnsName(name.as_str().try_into()?),
                })
            })
            .collect::<Result<_, rcgen::Error>>()?;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![if client {
            ExtendedKeyUsagePurpose::ClientAuth
        } else {
            ExtendedKeyUsagePurpose::ServerAuth
        }];
        params.use_authority_key_identifier_extension = true;
        set_validity(&mut params, LEAF_VALIDITY)?;
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let certificate = params.signed_by(&key, &self.issuer, &self.key)?;
        Ok(Issued {
            cert_pem: certificate.pem(),
            key_pem: key.serialize_pem(),
        })
    }
}

/// Registry accounts. htpasswd has no ACL, so both accounts can push and pull;
/// they stay separate so that node credentials can be rotated on their own.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub(crate) push_user: String,
    pub(crate) push_password: String,
    pub(crate) pull_user: String,
    pub(crate) pull_password: String,
}

impl Credentials {
    pub(crate) fn load_or_create(directory: &Path) -> Result<Self> {
        create_private_dir(directory)?;
        let path = directory.join(CREDENTIALS);
        if fs::symlink_metadata(&path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            let random = SystemRandom::new();
            let credentials = Self {
                push_user: "k1ss-push".into(),
                push_password: random_password(&random)?,
                pull_user: "k1ss-pull".into(),
                pull_password: random_password(&random)?,
            };
            let json = serde_json::to_vec(&credentials)?;
            write_atomically(directory, &path, &json, true)?;
        }
        Self::load(directory)
    }

    /// Reads the accounts created by [`Self::load_or_create`] without creating them.
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        let bytes = read_private(&directory.join(CREDENTIALS), "registry credentials")?;
        serde_json::from_slice(&bytes).context("Invalid registry credentials file")
    }

    /// Renders the htpasswd file the registry checks with bcrypt.
    pub(crate) fn htpasswd(&self) -> Result<String> {
        let push = bcrypt::hash(&self.push_password, BCRYPT_COST)?;
        let pull = bcrypt::hash(&self.pull_password, BCRYPT_COST)?;
        Ok(format!(
            "{}:{push}\n{}:{pull}\n",
            self.push_user, self.pull_user
        ))
    }
}

/// Reads the CA certificate created by [`Authority::load_or_create`] without
/// creating it or touching its key.
pub(crate) fn read_ca_pem(directory: &Path) -> Result<String> {
    let pem = fs::read_to_string(directory.join(CA_CERT))
        .context("The build CA certificate is unavailable")?;
    let (_, parsed) = parse_x509_pem(pem.as_bytes()).context("Invalid build CA certificate")?;
    parsed
        .parse_x509()
        .context("Invalid build CA certificate")?;
    Ok(pem)
}

/// Tells whether `cert_pem` was signed by the CA in `ca_pem` for the DNS name
/// `dns`, matches `key_pem` and stays valid for longer than `renew_before`.
pub(crate) fn dns_leaf_is_current(
    cert_pem: &str,
    key_pem: &str,
    ca_pem: &str,
    dns: &str,
    renew_before: Duration,
) -> bool {
    let check = || -> Result<bool> {
        let (_, ca) = parse_x509_pem(ca_pem.as_bytes())?;
        let ca = ca.parse_x509()?;
        let (_, leaf) = parse_x509_pem(cert_pem.as_bytes())?;
        let leaf = leaf.parse_x509()?;
        let ca_key = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            &ca.public_key().subject_public_key.data,
        );
        if ca_key
            .verify(leaf.tbs_certificate.as_ref(), &leaf.signature_value.data)
            .is_err()
        {
            return Ok(false);
        }
        let names_dns = leaf.subject_alternative_name()?.is_some_and(|names| {
            names
                .value
                .general_names
                .contains(&x509_parser::extensions::GeneralName::DNSName(dns))
        });
        let fresh = leaf
            .validity()
            .time_to_expiration()
            .is_some_and(|left| left.unsigned_abs() > renew_before);
        let key = KeyPair::from_pem(key_pem)?;
        Ok(names_dns && fresh && leaf.public_key().raw == key.public_key_der().as_slice())
    };
    check().unwrap_or(false)
}

fn ca_params() -> Result<CertificateParams> {
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name(CA_NAME);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    set_validity(&mut params, CA_VALIDITY)?;
    Ok(params)
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, common_name);
    name
}

fn set_validity(params: &mut CertificateParams, validity: Duration) -> Result<()> {
    let now = date_time_ymd(1970, 1, 1) + SystemTime::now().duration_since(UNIX_EPOCH)?;
    params.not_before = now - CLOCK_SKEW;
    params.not_after = now + validity;
    let mut serial = [0; 16];
    SystemRandom::new()
        .fill(&mut serial)
        .map_err(|_| anyhow!("Failed to generate a certificate serial number"))?;
    serial[0] &= 0x7f;
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    Ok(())
}

fn load_or_create_key(path: &Path) -> Result<KeyPair> {
    if fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let directory = path.parent().context("The CA key has no directory")?;
        write_atomically(directory, path, key.serialize_pem().as_bytes(), true)?;
    }
    let pem = String::from_utf8(read_private(path, "build CA key")?)?;
    KeyPair::from_pem(&pem).context("Invalid build CA key")
}

fn ensure_matches_key(pem: &str, key: &KeyPair) -> Result<()> {
    let (_, parsed) = parse_x509_pem(pem.as_bytes()).context("Invalid build CA certificate")?;
    let certificate = parsed
        .parse_x509()
        .context("Invalid build CA certificate")?;
    ensure!(
        certificate.public_key().raw == key.public_key_der().as_slice(),
        "The build CA certificate does not match its key"
    );
    Ok(())
}

fn random_password(random: &SystemRandom) -> Result<String> {
    let mut bytes = [0; 32];
    random
        .fill(&mut bytes)
        .map_err(|_| anyhow!("Failed to generate a registry password"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn create_private_dir(directory: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    Ok(())
}

/// Writes `bytes` through a 0600 temporary file. With `keep_existing`, a file that
/// appeared meanwhile wins so that concurrent creators agree on one value.
fn write_atomically(
    directory: &Path,
    path: &Path,
    bytes: &[u8],
    keep_existing: bool,
) -> Result<()> {
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    if keep_existing {
        match staged.persist_noclobber(path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    } else {
        staged.persist(path)?;
    }
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn read_private(path: &Path, label: &str) -> Result<Vec<u8>> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("The {label} is unavailable"))?;
    ensure!(
        metadata.is_file() && metadata.mode() & 0o777 == 0o600,
        "The {label} file must be a regular file with mode 0600"
    );
    Ok(fs::read(path)?)
}

#[cfg(test)]
mod tests {
    use std::{net::IpAddr, os::unix::fs::MetadataExt};

    use anyhow::Result;
    use x509_parser::{extensions::GeneralName, pem::parse_x509_pem};

    use super::*;

    #[test]
    fn authority_is_reused_across_loads() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = Authority::load_or_create(directory.path())?;
        let second = Authority::load_or_create(directory.path())?;
        assert_eq!(first.ca_pem(), second.ca_pem());
        Ok(())
    }

    #[test]
    fn issued_certificate_carries_requested_sans_and_chains_to_ca() -> Result<()> {
        let directory = tempfile::tempdir()?;
        Authority::load_or_create(directory.path())?;
        let authority = Authority::load_or_create(directory.path())?;
        let address: IpAddr = "10.77.0.1".parse()?;
        let issued = authority.issue(
            "k1ss-registry",
            &[San::Ip(address), San::Dns("registry.k1ss".into())],
            false,
        )?;

        let (_, ca_pem) = parse_x509_pem(authority.ca_pem().as_bytes())?;
        let ca = ca_pem.parse_x509()?;
        let (_, leaf_pem) = parse_x509_pem(issued.cert_pem.as_bytes())?;
        let leaf = leaf_pem.parse_x509()?;

        assert_eq!(leaf.issuer(), ca.subject());
        let ca_key = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            &ca.public_key().subject_public_key.data,
        );
        let signed = leaf.tbs_certificate.as_ref();
        let signature = &leaf.signature_value.data;
        assert!(ca_key.verify(signed, signature).is_ok());
        assert!(ca_key.verify(b"other", signature).is_err());
        let names = leaf
            .subject_alternative_name()?
            .expect("subject alternative names")
            .value
            .general_names
            .clone();
        assert!(names.contains(&GeneralName::IPAddress(&[10, 77, 0, 1])));
        assert!(names.contains(&GeneralName::DNSName("registry.k1ss")));
        let usage = leaf
            .extended_key_usage()?
            .expect("extended key usage")
            .value;
        assert!(usage.server_auth && !usage.client_auth);

        let ca_key_pem = std::fs::read_to_string(directory.path().join("ca.key"))?;
        assert_ne!(issued.key_pem.trim(), ca_key_pem.trim());
        assert!(!issued.key_pem.contains(ca_key_pem.trim()));
        Ok(())
    }

    #[test]
    fn client_certificates_carry_the_client_usage() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let authority = Authority::load_or_create(directory.path())?;
        let issued = authority.issue(
            "k1ss-controller",
            &[San::Dns("k1ss-controller".into())],
            true,
        )?;
        let (_, pem) = parse_x509_pem(issued.cert_pem.as_bytes())?;
        let leaf = pem.parse_x509()?;
        let usage = leaf
            .extended_key_usage()?
            .expect("extended key usage")
            .value;
        assert!(usage.client_auth && !usage.server_auth);
        Ok(())
    }

    #[test]
    fn dns_leaf_is_current_checks_issuer_name_key_and_expiry() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let authority = Authority::load_or_create(directory.path())?;
        let ca = authority.ca_pem();
        let issued = authority.issue(
            "buildkitd",
            &[San::Dns("buildkitd.k1ss.internal".into())],
            false,
        )?;
        let renew = Duration::from_secs(30 * 24 * 60 * 60);
        let current = |cert: &str, key: &str, ca: &str, name: &str, renew| {
            dns_leaf_is_current(cert, key, ca, name, renew)
        };
        assert!(current(
            &issued.cert_pem,
            &issued.key_pem,
            ca,
            "buildkitd.k1ss.internal",
            renew
        ));
        assert!(!current(
            &issued.cert_pem,
            &issued.key_pem,
            ca,
            "other.k1ss.internal",
            renew
        ));
        let other = authority.issue(
            "buildkitd",
            &[San::Dns("buildkitd.k1ss.internal".into())],
            false,
        )?;
        assert!(!current(
            &issued.cert_pem,
            &other.key_pem,
            ca,
            "buildkitd.k1ss.internal",
            renew
        ));
        // Leaf certificates last two years: a three-year margin means renewal.
        let near_expiry = Duration::from_secs(3 * 365 * 24 * 60 * 60);
        assert!(!current(
            &issued.cert_pem,
            &issued.key_pem,
            ca,
            "buildkitd.k1ss.internal",
            near_expiry
        ));
        let foreign = tempfile::tempdir()?;
        let foreign = Authority::load_or_create(foreign.path())?;
        assert!(!current(
            &issued.cert_pem,
            &issued.key_pem,
            foreign.ca_pem(),
            "buildkitd.k1ss.internal",
            renew
        ));
        assert!(!current(
            "garbage",
            &issued.key_pem,
            ca,
            "buildkitd.k1ss.internal",
            renew
        ));
        Ok(())
    }

    #[test]
    fn key_files_are_private() -> Result<()> {
        let directory = tempfile::tempdir()?;
        Authority::load_or_create(directory.path())?;
        Credentials::load_or_create(directory.path())?;
        for name in ["ca.key", "registry-credentials.json"] {
            let metadata = std::fs::metadata(directory.path().join(name))?;
            assert_eq!(metadata.mode() & 0o777, 0o600, "{name}");
        }
        Ok(())
    }

    #[test]
    fn read_only_loaders_never_create_the_material() -> Result<()> {
        let directory = tempfile::tempdir()?;
        assert!(read_ca_pem(directory.path()).is_err());
        assert!(Credentials::load(directory.path()).is_err());
        assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
        let authority = Authority::load_or_create(directory.path())?;
        let created = Credentials::load_or_create(directory.path())?;
        assert_eq!(read_ca_pem(directory.path())?, authority.ca_pem());
        assert!(Credentials::load(directory.path())? == created);
        Ok(())
    }

    #[test]
    fn credentials_are_reused_across_loads() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = Credentials::load_or_create(directory.path())?;
        let second = Credentials::load_or_create(directory.path())?;
        assert!(first == second);
        assert_ne!(first.push_password, first.pull_password);
        assert_eq!(first.push_password.len(), 43);
        Ok(())
    }

    #[test]
    fn htpasswd_verifies_pull_and_push_passwords() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let credentials = Credentials::load_or_create(directory.path())?;
        let htpasswd = credentials.htpasswd()?;
        let lines: Vec<&str> = htpasswd.lines().collect();
        assert_eq!(lines.len(), 2);
        for (user, password) in [
            (&credentials.push_user, &credentials.push_password),
            (&credentials.pull_user, &credentials.pull_password),
        ] {
            let line = lines
                .iter()
                .find(|line| line.starts_with(&format!("{user}:")))
                .expect("htpasswd line");
            let (_, hash) = line.split_once(':').expect("user:hash");
            assert!(bcrypt::verify(password, hash)?);
            assert!(!bcrypt::verify("wrong", hash)?);
        }
        Ok(())
    }
}
