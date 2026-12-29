//! RSA-Prüfung mit festen Testvektoren (mit `openssl` erzeugt, privater Schlüssel verworfen:
//! kein Schlüssel im Repository). Die EC-Verfahren prüfen die Tests gegen den Server.

#![allow(clippy::unwrap_used)]

use contextra::SystemClock;

use super::*;

const MODULUS: &str = concat!(
    "vwTQaluvEPY7SR3uMrPrugo-bcT78EKvJl4UGVtOrEBvnIUvY5UnpN7-QdpfkeXk_-6GpcKKVtGZH-_p",
    "MJcLR3H9ncLiQ1eT84EKUEIQaDZC8Kuey2fljvTwu5setaLlrVVt830b4m2mMq3aXUJwOEtwTptafITv",
    "ORJjrrV9JtNvmu4UFsA0H4WUl9sGAHkKO_YUyIieuxUqnF3aNefyPgZ0V2FQm9urtrv6kyjkgdGPI_SE",
    "L0492Rb9i4FisfNHJmDZeaE6i-kp0jUktvn30Hi6KurWyBnbQobSN-_A3i6nEoEV8898HUJmU90EBX7M",
    "dD_TCzOahc4FDT3hM-Cl7Q",
);
const RS256_TOKEN: &str = concat!(
    "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCIsImtpZCI6ImZlc3QifQ.eyJpc3MiOiJodHRwczovL2F1c",
    "3N0ZWxsZXIuZXhhbXBsZSIsImF1ZCI6ImNvbnRleHRyYSIsImV4cCI6NDEwMjQ0NDgwMCwiZ3JvdXBzI",
    "jpbImciXX0.o_WexcaUtvYewVItnUvRMzG3OeVCUy4Jdl96Uxr_JQQqGjolgu6G4oiplYF_OzEDoHQO_",
    "efcdFxi7qjIux6N0Mg_0QokJrQ2pjPhbQhiUEbAN34v1Ckz3Ofqo0Mx-A4uNdzplkyK7m7sOjoBj2ogD",
    "GUvIVi5vTGGiXFSF8aj4c_72c1ayI6cNDx76tDhA1Y7K_2FtPYDTB4ytnOjYYEzjbRDYGrFYzzW51531",
    "Y8IgCwTy4RQ_XvjS8o4leWbPDIhiepO18dc6S7vfgJRBtZFkv4B7-HrCwdb233llZWe_g_Q0R8g1QuHB",
    "opH0Yvij4JMFOMsnPeVk0Vpzd_4Ilg9Hg",
);
const PS256_TOKEN: &str = concat!(
    "eyJhbGciOiJQUzI1NiIsInR5cCI6IkpXVCIsImtpZCI6ImZlc3QifQ.eyJpc3MiOiJodHRwczovL2F1c",
    "3N0ZWxsZXIuZXhhbXBsZSIsImF1ZCI6ImNvbnRleHRyYSIsImV4cCI6NDEwMjQ0NDgwMCwiZ3JvdXBzI",
    "jpbImciXX0.lIfGU7XiFLdHjtVvZJb1_92qKy-nRwqhZhkUyUyVTQvrFw9T-d6VaOOGYdc1r460UbIuT",
    "448YVHb3FGo0-FPYuR0Dho6kVOualZNwKouyqJnnTy-Q_2LYzQplzim2Tn6356P-MHnarPOMT3E0kURp",
    "66ZGYZix6H-VnvzU0wlm2FrgPQ7sgQMOkCB27HkH2_rB_BpPvvst5nT0voiQ9Sr8LQok0sgQyuuL8ZZr",
    "ZZOnaBDU7vuPhZ6xZF1h3lTLosMLNLKUh2Dj-2hes-bL_rjHF0Mhx4DFsXk90rkTu5ZSbTCll7hyQ56D",
    "0__BXNeKSa06k3msTgfW404bI2x0f9JVw",
);

async fn oidc() -> Oidc {
    let config: OidcConfig = toml::from_str(
        "issuer = \"https://aussteller.example\"\naudience = \"contextra\"\n\
         algorithms = [\"RS256\", \"PS256\"]",
    )
    .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let oidc = Oidc::new(&config, None, Arc::clone(&clock)).unwrap();
    let jwk: Jwk = serde_json::from_value(serde_json::json!({
        "kty": "RSA", "use": "sig", "kid": "fest", "n": MODULUS, "e": "AQAB"
    }))
    .unwrap();
    *oidc.source.cache.write().await = Some(Keys {
        fetched_ns: clock.monotonic_nanos(),
        keys: vec![Arc::new(SigningKey::from_jwk(&jwk).unwrap())],
    });
    oidc
}

#[tokio::test]
async fn rsa_verfahren_pruefen_die_signatur() {
    let oidc = oidc().await;
    for token in [RS256_TOKEN, PS256_TOKEN] {
        let groups = oidc.verify(token).await.unwrap();
        assert_eq!(groups, BTreeSet::from(["g".to_string()]));
        // Ein Zeichen der Signatur verändert.
        let at = token.len() - 20;
        let other = if &token[at..=at] == "A" { "B" } else { "A" };
        let forged = format!("{}{other}{}", &token[..at], &token[at + 1..]);
        assert_eq!(oidc.verify(&forged).await, Err(OidcError::Rejected));
    }
    // Die Signatur eines Verfahrens gilt nicht für das andere.
    let (ps_head, _) = PS256_TOKEN.split_once('.').unwrap();
    let (_, rs_rest) = RS256_TOKEN.split_once('.').unwrap();
    let mixed = format!("{ps_head}.{rs_rest}");
    assert_eq!(oidc.verify(&mixed).await, Err(OidcError::Rejected));
}
