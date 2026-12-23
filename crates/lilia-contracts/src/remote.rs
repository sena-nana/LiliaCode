/// Remote-control wire contract shared by the PC bridge and the Android client.
pub const REMOTE_CONTROL_CONTRACT_JSON: &str =
    include_str!("../contracts/remote-control-command-contract.json");

/// Pairing URI parameter carrying the lowercase hex SHA-256 of the bridge's DER certificate.
///
/// Present exactly when the bridge serves its own certificate; clients must pin it.
pub const REMOTE_PAIRING_FINGERPRINT_PARAM: &str = "fp";

/// DNS-SD service type announced on the LAN while the bridge accepts non-loopback clients.
pub const REMOTE_DISCOVERY_SERVICE_TYPE: &str = "_lilia-remote._tcp";

/// DNS-SD TXT key carrying the same fingerprint as [`REMOTE_PAIRING_FINGERPRINT_PARAM`].
///
/// Discovery is unauthenticated: a client may use it only to locate a PC whose fingerprint it
/// already trusts from a pairing link.
pub const REMOTE_DISCOVERY_FINGERPRINT_KEY: &str = "fp";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_the_published_contract() {
        let contract: serde_json::Value =
            serde_json::from_str(REMOTE_CONTROL_CONTRACT_JSON).expect("contract JSON");
        assert_eq!(
            contract["pairingUri"]["parameters"]["certificateFingerprint"],
            REMOTE_PAIRING_FINGERPRINT_PARAM
        );
        assert_eq!(
            contract["discovery"]["serviceType"],
            REMOTE_DISCOVERY_SERVICE_TYPE
        );
        assert_eq!(
            contract["discovery"]["certificateFingerprintKey"],
            REMOTE_DISCOVERY_FINGERPRINT_KEY
        );
    }
}
