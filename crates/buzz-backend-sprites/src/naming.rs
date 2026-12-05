//! Identity derivation and the sprite-naming contract (spec §Deploy State
//! Machine step 0/1, realized for Fly Sprites).
//!
//! Every name and label below is derived from the pubkey the provider decoded
//! itself from `private_key_nsec` — never from a caller-supplied pubkey.
//!
//! Sprites have no key/value label maps — labels are a flat list of strings —
//! and the two platform generations do not accept the same strings, so this
//! binding has two spellings of the same facts:
//!
//! - **Portable** (`key.value`): lowercase letters, digits, `.` and `-` only,
//!   at most 63 characters. Sprites 2 rejects a label containing `=` or `/`
//!   (400 "has invalid format") and the longest label measured there is 67
//!   characters (2026-12-05), so the 64-hex pubkey travels as two 32-hex
//!   halves. Every sprite this provider creates carries these.
//! - **Legacy** (`key=value` under `buzz.block.xyz/`): what every sprite
//!   created before the portable spelling carries, and what a Sprites 1 org's
//!   connector policy and an older provider binary match on. A new sprite gets
//!   them too wherever the platform accepts them (see `reconcile`).
//!
//! Reads accept either spelling. Nothing is truncated in either, so there is
//! no truncation-collision hazard to fence.

use nostr::nips::nip19::FromBech32;

/// Management-marker value: which binding owns the object. Distinct from the
/// Kubernetes binding's marker so the two providers never treat each other's
/// resources as adoptable.
pub const MANAGED_BY: &str = "buzz-backend-sprites";

/// Label key carrying [`MANAGED_BY`].
pub const LABEL_MANAGED_BY: &str = "buzz.block.xyz.managed-by";

/// Label key carrying [`BINDING_VERSION`] — the marker's schema half.
pub const LABEL_BINDING_VERSION: &str = "buzz.block.xyz.binding-version";

/// Schema version of the sprite layout this provider writes. Bumped when the
/// in-VM layout or label contract changes in a way an older provider would
/// mis-handle.
pub const BINDING_VERSION: &str = "1";

/// Label keys: the full 64-hex pubkey as its first and last 32 hex digits.
/// Load-bearing — per §Deploy State Machine step 1 the two together MUST
/// equal the derived pubkey before the provider no-ops against a sprite,
/// provisions it, or returns its name.
pub const LABEL_AGENT_PUBKEY_HI: &str = "buzz.block.xyz.agent-pubkey-hi";
pub const LABEL_AGENT_PUBKEY_LO: &str = "buzz.block.xyz.agent-pubkey-lo";

/// The legacy spelling of the same three facts (`key=value`).
const LEGACY_LABEL_MANAGED_BY: &str = "buzz.block.xyz/managed-by";
const LEGACY_LABEL_BINDING_VERSION: &str = "buzz.block.xyz/binding-version";
const LEGACY_LABEL_AGENT_PUBKEY_FULL: &str = "buzz.block.xyz/agent-pubkey-full";

/// An agent identity the provider derived itself, plus every name it implies.
///
/// Constructing this type is the *only* way to obtain the names — so a
/// caller-supplied pubkey cannot reach a sprite name by any path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentity {
    pubkey_hex: String,
}

impl AgentIdentity {
    /// Derive from the payload's `private_key_nsec`.
    ///
    /// Accepts bech32 `nsec1…`; a malformed or undecodable key is an
    /// immediate error, before any substrate read or mutation
    /// (§Deploy State Machine step 0).
    pub fn from_nsec(nsec: &str) -> Result<Self, String> {
        let secret = nostr::SecretKey::from_bech32(nsec.trim())
            .map_err(|_| "private_key_nsec is not a decodable nsec1 key".to_string())?;
        let keys = nostr::Keys::new(secret);
        Ok(Self {
            pubkey_hex: keys.public_key().to_hex(),
        })
    }

    /// Full 64-hex public key — the label value and the comparison operand
    /// for candidate authentication.
    pub fn pubkey_hex(&self) -> &str {
        &self.pubkey_hex
    }

    /// Deterministic sprite name, also the returned `agent_id`. Sprite names
    /// surface in the `https://<name>-<org>.sprites.app` hostname, so DNS
    /// label rules apply; `buzz-agent-` + 12 hex is well inside them.
    pub fn sprite_name(&self) -> String {
        format!("buzz-agent-{}", &self.pubkey_hex[..12])
    }

    /// The label set stamped on the sprite at create — identity plus the
    /// management marker, in the portable spelling. Identity never changes,
    /// which is why these live as control-plane labels while the provision
    /// fingerprint lives in-VM (checkpoint restore rolls artifacts and record
    /// together).
    pub fn labels(&self) -> Vec<String> {
        let (hi, lo) = self.pubkey_hex.split_at(32);
        vec![
            format!("{LABEL_MANAGED_BY}.{MANAGED_BY}"),
            format!("{LABEL_BINDING_VERSION}.{BINDING_VERSION}"),
            format!("{LABEL_AGENT_PUBKEY_HI}.{hi}"),
            format!("{LABEL_AGENT_PUBKEY_LO}.{lo}"),
        ]
    }

    /// The same facts in the legacy spelling. Stamped beside [`Self::labels`]
    /// where the platform accepts them, because a connector policy requires
    /// every label it lists and so can name only one spelling: a Sprites 1
    /// org's policy, and its older sprites, have this one.
    pub fn legacy_labels(&self) -> Vec<String> {
        vec![
            format!("{LEGACY_LABEL_MANAGED_BY}={MANAGED_BY}"),
            format!("{LEGACY_LABEL_BINDING_VERSION}={BINDING_VERSION}"),
            format!("{LEGACY_LABEL_AGENT_PUBKEY_FULL}={}", self.pubkey_hex),
        ]
    }

    /// Authenticate a sprite's labels against this identity (§Deploy State
    /// Machine step 1 + the auto-repair fence). `true` only when the sprite
    /// carries BOTH our management marker and the exact full pubkey, each in
    /// either spelling. Identity evidence without ownership evidence — or
    /// vice versa, or half a pubkey — fails closed to the operator.
    pub fn verify_labels(&self, labels: &[String]) -> bool {
        let has = |label: &String| labels.iter().any(|l| l == label);
        let portable = self.labels();
        let legacy = self.legacy_labels();
        let marker = has(&portable[0]) || has(&legacy[0]);
        let pubkey = (has(&portable[2]) && has(&portable[3])) || has(&legacy[2]);
        marker && pubkey
    }
}

/// A fresh generation token: 8 lowercase hex chars from the OS RNG.
///
/// Appears in the per-attempt env-file name and as
/// `BUZZ_MANAGED_AGENT_START_NONCE`, so the attempt and the harness's
/// lifecycle-frame correlator are one identity (§Launch data tier 3).
pub fn new_generation() -> String {
    use rand::RngExt;
    let n: u32 = rand::rng().random();
    format!("{n:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed test key. Deriving the pubkey (rather than hardcoding both
    /// halves) is the point: the test exercises the same derivation the
    /// reconciler depends on.
    fn identity() -> AgentIdentity {
        let keys = nostr::Keys::generate();
        let nsec = {
            use nostr::nips::nip19::ToBech32;
            keys.secret_key().to_bech32().unwrap()
        };
        let id = AgentIdentity::from_nsec(&nsec).unwrap();
        assert_eq!(id.pubkey_hex(), keys.public_key().to_hex());
        id
    }

    #[test]
    fn rejects_malformed_nsec() {
        for bad in ["", "nsec1", "not-a-key", "npub1abc"] {
            assert!(
                AgentIdentity::from_nsec(bad).is_err(),
                "accepted malformed key {bad:?}"
            );
        }
    }

    #[test]
    fn tolerates_surrounding_whitespace() {
        let keys = nostr::Keys::generate();
        use nostr::nips::nip19::ToBech32;
        let nsec = keys.secret_key().to_bech32().unwrap();
        let padded = format!("  {nsec}\n");
        assert_eq!(
            AgentIdentity::from_nsec(&padded).unwrap().pubkey_hex(),
            keys.public_key().to_hex()
        );
    }

    #[test]
    fn sprite_name_is_deterministic_and_dns_safe() {
        let id = identity();
        assert_eq!(id.sprite_name(), id.sprite_name());
        assert_eq!(
            id.sprite_name(),
            format!("buzz-agent-{}", &id.pubkey_hex()[..12])
        );
        // DNS label: ≤63 chars, lowercase alnum + '-', no edge hyphens.
        assert!(id.sprite_name().len() <= 63);
        assert!(id
            .sprite_name()
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert!(!id.sprite_name().starts_with('-') && !id.sprite_name().ends_with('-'));
    }

    /// The portable spelling is what a Sprites 2 org accepts: no `=` or `/`
    /// (rejected there with 400 "has invalid format"), and nothing longer
    /// than the 67 characters measured to be accepted (2026-12-05).
    #[test]
    fn portable_labels_use_only_characters_both_generations_accept() {
        let id = identity();
        let labels = id.labels();
        assert!(labels.contains(&format!("{LABEL_MANAGED_BY}.{MANAGED_BY}")));
        assert!(labels.contains(&format!("{LABEL_BINDING_VERSION}.{BINDING_VERSION}")));
        for label in &labels {
            assert!(label.len() <= 63, "{label} is {} characters", label.len());
            assert!(
                label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'),
                "{label} has a character Sprites 2 is not known to accept"
            );
        }
        // The two halves are the whole pubkey, in order.
        let half = |key: &str| {
            let prefix = format!("{key}.");
            labels
                .iter()
                .find_map(|l| l.strip_prefix(&prefix))
                .unwrap_or_else(|| panic!("no {key} label"))
                .to_string()
        };
        assert_eq!(
            half(LABEL_AGENT_PUBKEY_HI) + &half(LABEL_AGENT_PUBKEY_LO),
            id.pubkey_hex()
        );
    }

    /// The legacy spelling is byte-for-byte what earlier providers wrote:
    /// existing sprites, and a Sprites 1 connector policy, match on it.
    #[test]
    fn legacy_labels_are_the_spelling_existing_sprites_carry() {
        let id = identity();
        assert_eq!(
            id.legacy_labels(),
            [
                "buzz.block.xyz/managed-by=buzz-backend-sprites".to_string(),
                "buzz.block.xyz/binding-version=1".to_string(),
                format!("buzz.block.xyz/agent-pubkey-full={}", id.pubkey_hex()),
            ]
        );
    }

    /// Ownership evidence and identity evidence are BOTH required — an object
    /// carrying only one is foreign and must fail closed (§auto-repair fence).
    /// Either spelling is evidence: a sprite created before the portable one
    /// carries only the legacy labels, a Sprites 2 sprite only the portable.
    #[test]
    fn verification_requires_marker_and_exact_pubkey_in_either_spelling() {
        let id = identity();
        let both = [id.labels(), id.legacy_labels()].concat();
        for ours in [id.labels(), id.legacy_labels(), both] {
            assert!(id.verify_labels(&ours), "{ours:?}");
        }

        // Marker without identity: a different agent's sprite.
        let other = identity();
        assert!(!id.verify_labels(&other.labels()));
        assert!(!id.verify_labels(&other.legacy_labels()));

        // Identity without marker: a look-alike nothing we own.
        assert!(!id.verify_labels(&id.labels()[2..]));
        assert!(!id.verify_labels(&id.legacy_labels()[2..]));

        // Half a pubkey is not a pubkey: our marker and first half, beside
        // another agent's second half.
        let mut half = id.labels();
        half[3] = other.labels()[3].clone();
        assert!(!id.verify_labels(&half));

        // Neither.
        assert!(!id.verify_labels(&["user-label".to_string()]));
    }
}
