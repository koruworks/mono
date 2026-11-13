// SPDX-License-Identifier: MPL-2.0

//! The invitation code: the text one person gives another so that the other
//! person's app can dial the inviter's device and claim a workspace
//! invitation. A pure codec — no I/O, no network types, no clock. Nothing here
//! issues, stores or redeems an invitation; it only turns the parts a claim
//! needs into one canonical piece of text and back.
//!
//! # What the code carries, and what it deliberately does not
//!
//! The workspace id, the invitation instance (the admission backend's
//! [`AdmissionInvitationId`]), the 32-byte bearer secret whose digest the
//! signed Issue fact keeps, and the address of the device that answers the
//! claim: its endpoint id, an optional relay URL and up to sixteen direct
//! socket addresses. **No workspace name, inviter name, role or expiry**: a
//! name would leak to anyone who sees the text, and role and expiry are read
//! from the inviter before the person accepts.
//!
//! # Text
//!
//! `koru-invite:v1:` followed by the unpadded URL-safe base64 of
//! `payload || crc32`. The prefix shape and the alphabet are the link-device
//! code's (`koru-pair:v1c:` + unpadded URL-safe base64), so the two kinds of
//! code look alike; the marker differs, so neither can be taken for the
//! other. Unlike the link-device code, which travels as a QR image with its
//! own error correction, this one is pasted, so it carries a checksum.
//!
//! The payload, all integers big-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 16 | workspace id (UUID bytes) |
//! | 16 | invitation instance id (UUID bytes) |
//! | 32 | invitation secret |
//! | 32 | inviter endpoint id (an Ed25519 public key) |
//! | 2 | relay URL length `n`, 0 when there is no relay, at most 512 |
//! | `n` | relay URL, UTF-8, in the URL parser's canonical serialization |
//! | 1 | direct address count, at most 16 |
//! | 7 or 19 each | tag `4` + IPv4 (4) + port (2), or tag `6` + IPv6 (16) + port (2) |
//!
//! The four check bytes are the CRC-32 (IEEE, as in zlib and PNG) of the
//! ASCII prefix followed by the payload, so the version is bound to the bytes.
//!
//! # One canonical text
//!
//! [`InvitationCode::to_text`] is the only spelling a code has. Parsing
//! tolerates exactly the presentation differences of [`is_presentation`]
//! (whitespace and line breaks a chat program or mail client inserts when it
//! wraps a long line, wherever they fall) and nothing else: the prefix is
//! case-sensitive, padding, a trailing-bit remainder, an IPv4-mapped IPv6
//! address, a duplicate address, a non-canonical relay URL and trailing bytes
//! all refuse. Construction canonicalizes instead (see [`InviterAddress::new`]);
//! parsing only accepts what construction would have produced.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::WorkspaceId;
use crate::ids::AdmissionInvitationId;

/// The marker that makes a piece of text an invitation code, before the version.
pub const MARKER: &str = "koru-invite:";
/// The only version this build reads and writes.
pub const VERSION: u32 = 1;
/// The longest relay URL a code carries, in bytes of its canonical form.
pub const MAX_RELAY_URL_BYTES: usize = 512;
/// The most direct socket addresses a code carries.
pub const MAX_DIRECT_ADDRESSES: usize = 16;
/// The longest canonical v1 text: a 512-byte relay URL and sixteen IPv6
/// addresses. `tests::the_largest_code_is_exactly_the_stated_maximum` holds it.
pub const MAX_CODE_CHARS: usize = 1241;
/// The longest input [`InvitationCode::parse`] looks at, presentation
/// characters included. Checked first, before any work proportional to input.
pub const MAX_TEXT_BYTES: usize = 2048;

/// Canonical pasted code for the local Join API. Serde errors and Debug never
/// echo bearer text; owned text is zeroized on drop, including input failures.
#[derive(Clone)]
pub struct InvitationCodeText(Zeroizing<String>);
impl InvitationCodeText {
    pub fn parse(text: Zeroizing<String>) -> Result<Self, ParseError> {
        Ok(Self(InvitationCode::parse(&text)?.to_text()))
    }
    pub fn from_code(code: &InvitationCode) -> Self {
        Self(code.to_text())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for InvitationCodeText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InvitationCodeText(<redacted>)")
    }
}
impl serde::Serialize for InvitationCodeText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
impl<'de> serde::Deserialize<'de> for InvitationCodeText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Zeroizing::new(<String as serde::Deserialize>::deserialize(deserializer)?);
        Self::parse(value)
            .map_err(|_| serde::de::Error::custom("invalid workspace invitation code"))
    }
}
#[cfg(feature = "schema")]
impl schemars::JsonSchema for InvitationCodeText {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("InvitationCodeText")
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type":"string","maxLength":2048,"writeOnly":true,"description":"Bearer invitation code; redacted and zeroized by its owner."})
    }
}
const _: () = assert!(MAX_CODE_CHARS < MAX_TEXT_BYTES);

const PREFIX: &str = "koru-invite:v1:";
const SECRET_BYTES: usize = 32;
const SECRET_DIGEST_DOMAIN: &[u8] = b"koru:workspace-invitation-secret:v1\0";
const CHECK_BYTES: usize = 4;
const FIXED_BYTES: usize = 16 + 16 + SECRET_BYTES + 32;
const TAG_V4: u8 = 4;
const TAG_V6: u8 = 6;

/// The 256-bit bearer secret of one invitation. The Store keeps only its
/// digest, unsalted and forever, so it must be uniformly random: the caller
/// supplies it from a CSPRNG and this type never generates one. Its `Debug`
/// is redacted, it has no `Display` and no serde, and it is zeroized on drop.
pub struct InvitationSecret([u8; SECRET_BYTES]);

impl InvitationSecret {
    /// Refuses the all-zero value, the one secret a caller that forgot to fill
    /// its buffer would hand over.
    pub fn from_bytes(bytes: [u8; SECRET_BYTES]) -> Result<Self, InvalidPart> {
        let secret = Self(bytes);
        if secret.0.iter().all(|byte| *byte == 0) {
            return Err(InvalidPart::ZeroSecret);
        }
        Ok(secret)
    }

    /// The raw bytes, for the digest the Store compares and for the claim.
    /// Never log, format or persist them.
    pub fn expose(&self) -> &[u8; SECRET_BYTES] {
        &self.0
    }

    /// The scoped bearer-secret digest stored in `InvitationPolicy::secret_digest`.
    /// Fixed v1 input: the NUL-terminated domain, workspace UUID bytes,
    /// invitation-instance UUID bytes, then the 32 secret bytes. No text or
    /// serde encoding participates; this computes only a digest and does no I/O.
    pub fn digest(&self, workspace: WorkspaceId, instance: AdmissionInvitationId) -> [u8; 32] {
        let mut hash = blake3::Hasher::new();
        hash.update(SECRET_DIGEST_DOMAIN);
        hash.update(workspace.as_uuid().as_bytes());
        hash.update(instance.as_uuid().as_bytes());
        hash.update(&self.0);
        *hash.finalize().as_bytes()
    }

    /// Compare the scoped digest with the signed policy's stored digest,
    /// using the same constant-time primitive as secret equality.
    pub fn matches_digest(
        &self,
        workspace: WorkspaceId,
        instance: AdmissionInvitationId,
        expected: &[u8; 32],
    ) -> bool {
        self.digest(workspace, instance).ct_eq(expected).into()
    }
}

impl Clone for InvitationSecret {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

/// Constant-time, so comparing a received secret leaks no prefix length.
impl PartialEq for InvitationSecret {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}
impl Eq for InvitationSecret {}

impl fmt::Debug for InvitationSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InvitationSecret(<redacted>)")
    }
}

impl Drop for InvitationSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Where the device that answers the claim can be dialed. The codec checks
/// shape only; whether to dial loopback, or a relay outside the configured
/// list, is the network layer's decision.
#[derive(Clone, PartialEq, Eq)]
pub struct InviterAddress {
    endpoint_id: [u8; 32],
    relay_url: Option<String>,
    direct: Vec<SocketAddr>,
}

/// Routes locate a person's machine; only the endpoint prefix and route
/// counts belong in diagnostics, as for the collaborator transport's address.
impl fmt::Debug for InviterAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = self.endpoint_id[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        f.debug_struct("InviterAddress")
            .field("endpoint_id", &prefix)
            .field("relay", &self.relay_url.is_some())
            .field("direct_addresses", &self.direct.len())
            .finish()
    }
}

impl InviterAddress {
    /// Validates and canonicalizes. The endpoint id must be a valid Ed25519
    /// public key. A relay URL must be absolute http or https with a host and
    /// no user information, at most 512 bytes before and after the parser's
    /// canonical serialization, which is what the code stores. At most 16
    /// direct addresses are accepted; each is canonicalized (an IPv4-mapped
    /// IPv6 address becomes IPv4; the IPv6 flow label and scope id, which name
    /// nothing on another machine, are cleared), then refused if unspecified,
    /// multicast, broadcast or port 0. A repeat of an earlier address after
    /// canonicalization is dropped. Loopback is accepted.
    pub fn new(
        endpoint_id: [u8; 32],
        relay_url: Option<&str>,
        direct: &[SocketAddr],
    ) -> Result<Self, InvalidPart> {
        check_endpoint(&endpoint_id)?;
        let relay_url = relay_url.map(canonical_relay).transpose()?;
        if direct.len() > MAX_DIRECT_ADDRESSES {
            return Err(InvalidPart::TooManyAddresses);
        }
        let mut canonical = Vec::with_capacity(direct.len());
        for address in direct {
            let address = canonical_address(*address);
            check_address(address)?;
            if !canonical.contains(&address) {
                canonical.push(address);
            }
        }
        Ok(Self {
            endpoint_id,
            relay_url,
            direct: canonical,
        })
    }

    pub fn endpoint_id(&self) -> &[u8; 32] {
        &self.endpoint_id
    }

    /// The relay URL in its canonical serialization.
    pub fn relay_url(&self) -> Option<&str> {
        self.relay_url.as_deref()
    }

    pub fn direct_addresses(&self) -> &[SocketAddr] {
        &self.direct
    }
}

/// One invitation code. `Debug` is safe to log: the secret prints redacted.
/// It has no `Display`; [`Self::to_text`] is the only place the secret leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitationCode {
    workspace: WorkspaceId,
    instance: AdmissionInvitationId,
    secret: InvitationSecret,
    inviter: InviterAddress,
}

impl InvitationCode {
    /// Refuses a nil workspace or instance id, which no minted id is.
    pub fn new(
        workspace: WorkspaceId,
        instance: AdmissionInvitationId,
        secret: InvitationSecret,
        inviter: InviterAddress,
    ) -> Result<Self, InvalidPart> {
        if workspace.as_uuid().is_nil() {
            return Err(InvalidPart::NilWorkspace);
        }
        if instance.as_uuid().is_nil() {
            return Err(InvalidPart::NilInstance);
        }
        Ok(Self {
            workspace,
            instance,
            secret,
            inviter,
        })
    }

    pub fn workspace(&self) -> WorkspaceId {
        self.workspace
    }

    pub fn instance(&self) -> AdmissionInvitationId {
        self.instance
    }

    pub fn secret(&self) -> &InvitationSecret {
        &self.secret
    }

    pub fn inviter(&self) -> &InviterAddress {
        &self.inviter
    }

    /// The canonical text. It holds the secret, so it is zeroized on drop;
    /// a caller that copies it out owns that copy.
    pub fn to_text(&self) -> Zeroizing<String> {
        let payload = self.payload();
        seal(&payload)
    }

    /// Reads a pasted code. The length bound is checked before anything else;
    /// then the presentation characters are removed, the marker and version
    /// read, the base64 and checksum verified, and only then the content.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(ParseError::TooLong);
        }
        let mut cleaned = Zeroizing::new(String::with_capacity(text.len()));
        cleaned.extend(text.chars().filter(|c| !is_presentation(*c)));
        let rest = cleaned
            .strip_prefix(MARKER)
            .ok_or(ParseError::NotInvitationCode)?;
        let body = match read_version(rest)? {
            (VERSION, body) => body,
            (version, _) => return Err(ParseError::UnsupportedVersion { version }),
        };
        if body.len() > MAX_CODE_CHARS - PREFIX.len() {
            return Err(ParseError::TooLong);
        }
        let bytes = decode_base64(body.as_bytes()).ok_or(ParseError::Damaged)?;
        if bytes.len() < CHECK_BYTES {
            return Err(ParseError::Damaged);
        }
        let (payload, check) = bytes.split_at(bytes.len() - CHECK_BYTES);
        if crc32(&[PREFIX.as_bytes(), payload]).to_be_bytes() != check {
            return Err(ParseError::Damaged);
        }
        Self::from_payload(payload).map_err(ParseError::Malformed)
    }

    fn payload(&self) -> Zeroizing<Vec<u8>> {
        let relay = self.inviter.relay_url.as_deref().unwrap_or("");
        let addresses: usize = self
            .inviter
            .direct
            .iter()
            .map(|address| match address {
                SocketAddr::V4(_) => 7,
                SocketAddr::V6(_) => 19,
            })
            .sum();
        let mut out = Zeroizing::new(Vec::with_capacity(
            FIXED_BYTES + 2 + relay.len() + 1 + addresses + CHECK_BYTES,
        ));
        out.extend_from_slice(self.workspace.as_uuid().as_bytes());
        out.extend_from_slice(self.instance.as_uuid().as_bytes());
        out.extend_from_slice(&self.secret.0);
        out.extend_from_slice(&self.inviter.endpoint_id);
        // Both bounds are enforced at construction.
        out.extend_from_slice(&(relay.len() as u16).to_be_bytes());
        out.extend_from_slice(relay.as_bytes());
        out.push(self.inviter.direct.len() as u8);
        for address in &self.inviter.direct {
            match address {
                SocketAddr::V4(v4) => {
                    out.push(TAG_V4);
                    out.extend_from_slice(&v4.ip().octets());
                }
                SocketAddr::V6(v6) => {
                    out.push(TAG_V6);
                    out.extend_from_slice(&v6.ip().octets());
                }
            }
            out.extend_from_slice(&address.port().to_be_bytes());
        }
        out
    }

    fn from_payload(payload: &[u8]) -> Result<Self, InvalidPart> {
        let mut reader = Reader(payload);
        let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        let instance = AdmissionInvitationId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        let secret = InvitationSecret::from_bytes(reader.array()?)?;
        let endpoint_id: [u8; 32] = reader.array()?;
        check_endpoint(&endpoint_id)?;
        let relay_len = usize::from(u16::from_be_bytes(reader.array()?));
        let relay_url = match relay_len {
            0 => None,
            n if n > MAX_RELAY_URL_BYTES => return Err(InvalidPart::RelayUrlTooLong),
            n => {
                let raw = std::str::from_utf8(reader.take(n)?)
                    .map_err(|_| InvalidPart::RelayUrlInvalid)?;
                if canonical_relay(raw)? != raw {
                    return Err(InvalidPart::RelayUrlNotCanonical);
                }
                Some(raw.to_owned())
            }
        };
        let [count] = reader.array()?;
        if usize::from(count) > MAX_DIRECT_ADDRESSES {
            return Err(InvalidPart::TooManyAddresses);
        }
        let mut direct = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let [tag] = reader.array()?;
            let ip = match tag {
                TAG_V4 => IpAddr::from(reader.array::<4>()?),
                TAG_V6 => IpAddr::from(reader.array::<16>()?),
                _ => return Err(InvalidPart::UnknownAddressKind),
            };
            let address = SocketAddr::new(ip, u16::from_be_bytes(reader.array()?));
            check_address(address)?;
            if canonical_address(address) != address {
                return Err(InvalidPart::NonCanonicalAddress);
            }
            if direct.contains(&address) {
                return Err(InvalidPart::DuplicateAddress);
            }
            direct.push(address);
        }
        if !reader.0.is_empty() {
            return Err(InvalidPart::TrailingBytes);
        }
        Self::new(
            workspace,
            instance,
            secret,
            InviterAddress {
                endpoint_id,
                relay_url,
                direct,
            },
        )
    }
}

/// The characters a pasted code may carry anywhere without changing it:
/// ASCII whitespace (space, tab, line feed, form feed, carriage return),
/// no-break space (U+00A0, from copying out of a web page), zero-width space
/// (U+200B, which some chat programs insert as a line-break opportunity in a
/// long word) and U+FEFF (a byte-order mark at the start of copied text).
/// Every other character outside the code's own is refused.
pub fn is_presentation(c: char) -> bool {
    c.is_ascii_whitespace() || matches!(c, '\u{00A0}' | '\u{200B}' | '\u{FEFF}')
}

/// Why a piece of text is not a usable invitation code. No variant carries
/// any part of the input, so its `Debug` and `Display` are safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The text does not start with the invitation marker: arbitrary text, an
    /// empty paste, or a different kind of Koru code such as a link-device one.
    NotInvitationCode,
    /// An invitation code from a newer format: this build needs updating.
    UnsupportedVersion { version: u32 },
    /// An invitation code that was cut short or changed in transit: an
    /// unreadable version, a character outside the alphabet, an impossible
    /// length, or a checksum that does not match.
    Damaged,
    /// Longer than any invitation code this build reads.
    TooLong,
    /// The checksum holds but the content breaks a rule; not produced by any
    /// conforming issuer.
    Malformed(InvalidPart),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInvitationCode => f.write_str("not an invitation code"),
            Self::UnsupportedVersion { version } => write!(
                f,
                "invitation code version {version} needs a newer version of Koru"
            ),
            Self::Damaged => f.write_str("the invitation code is incomplete or damaged"),
            Self::TooLong => f.write_str("the text is too long to be an invitation code"),
            Self::Malformed(part) => write!(f, "the invitation code is malformed: {part}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// A part that may not be put into, or read out of, an invitation code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidPart {
    ZeroSecret,
    NilWorkspace,
    NilInstance,
    /// Not a valid Ed25519 public key, so no endpoint can have it.
    InvalidEndpointId,
    RelayUrlTooLong,
    /// Not an absolute URL with a host, or not UTF-8.
    RelayUrlInvalid,
    /// A scheme other than http or https.
    RelayUrlScheme,
    /// A user name or password in the URL.
    RelayUrlUserInfo,
    /// Read only: a relay URL spelled other than the parser's serialization.
    RelayUrlNotCanonical,
    TooManyAddresses,
    /// Unspecified, multicast, broadcast or port 0.
    ForbiddenAddress,
    /// Read only: an IPv4-mapped IPv6 address, which is written as IPv4.
    NonCanonicalAddress,
    /// Read only: the same address twice.
    DuplicateAddress,
    /// Read only: an address tag other than 4 or 6.
    UnknownAddressKind,
    /// Read only: the content ends inside a field.
    Truncated,
    /// Read only: bytes after the last address.
    TrailingBytes,
}

impl fmt::Display for InvalidPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroSecret => "the secret is all zero",
            Self::NilWorkspace => "the workspace id is nil",
            Self::NilInstance => "the invitation id is nil",
            Self::InvalidEndpointId => "the endpoint id is not a valid public key",
            Self::RelayUrlTooLong => "the relay URL is longer than 512 bytes",
            Self::RelayUrlInvalid => "the relay URL is not an absolute URL with a host",
            Self::RelayUrlScheme => "the relay URL is not http or https",
            Self::RelayUrlUserInfo => "the relay URL carries user information",
            Self::RelayUrlNotCanonical => "the relay URL is not in canonical form",
            Self::TooManyAddresses => "more than 16 direct addresses",
            Self::ForbiddenAddress => {
                "a direct address is unspecified, multicast, broadcast or port 0"
            }
            Self::NonCanonicalAddress => "a direct address is an IPv4-mapped IPv6 address",
            Self::DuplicateAddress => "a direct address appears twice",
            Self::UnknownAddressKind => "a direct address has an unknown kind",
            Self::Truncated => "the content ends early",
            Self::TrailingBytes => "the content has trailing bytes",
        })
    }
}

impl std::error::Error for InvalidPart {}

fn check_endpoint(endpoint_id: &[u8; 32]) -> Result<(), InvalidPart> {
    ed25519_dalek::VerifyingKey::from_bytes(endpoint_id)
        .map(|_| ())
        .map_err(|_| InvalidPart::InvalidEndpointId)
}

fn canonical_relay(value: &str) -> Result<String, InvalidPart> {
    if value.len() > MAX_RELAY_URL_BYTES {
        return Err(InvalidPart::RelayUrlTooLong);
    }
    let url = url::Url::parse(value).map_err(|_| InvalidPart::RelayUrlInvalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(InvalidPart::RelayUrlScheme);
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(InvalidPart::RelayUrlInvalid);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(InvalidPart::RelayUrlUserInfo);
    }
    let canonical = String::from(url);
    // Percent-encoding can lengthen what was given; the reader's bound holds.
    if canonical.len() > MAX_RELAY_URL_BYTES {
        return Err(InvalidPart::RelayUrlTooLong);
    }
    Ok(canonical)
}

fn canonical_address(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V4(_) => address,
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => SocketAddr::new(IpAddr::V6(*v6.ip()), v6.port()),
        },
    }
}

/// Applied to the canonical form, so a mapped spelling of a forbidden IPv4
/// address is refused as that address.
fn check_address(address: SocketAddr) -> Result<(), InvalidPart> {
    let forbidden = address.port() == 0
        || match canonical_address(address).ip() {
            IpAddr::V4(ip) => ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast(),
            IpAddr::V6(ip) => ip.is_unspecified() || ip.is_multicast(),
        };
    if forbidden {
        return Err(InvalidPart::ForbiddenAddress);
    }
    Ok(())
}

/// Reads `v<N>:` after the marker. `N` is a decimal without leading zeros of
/// at most nine digits, at least 1. Anything else is damage, not a version.
fn read_version(rest: &str) -> Result<(u32, &str), ParseError> {
    let after_v = rest.strip_prefix('v').ok_or(ParseError::Damaged)?;
    let (digits, body) = after_v.split_once(':').ok_or(ParseError::Damaged)?;
    if digits.is_empty()
        || digits.len() > 9
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ParseError::Damaged);
    }
    let version = digits.parse().map_err(|_| ParseError::Damaged)?;
    Ok((version, body))
}

fn seal(payload: &[u8]) -> Zeroizing<String> {
    let check = crc32(&[PREFIX.as_bytes(), payload]).to_be_bytes();
    let mut bytes = Zeroizing::new(Vec::with_capacity(payload.len() + CHECK_BYTES));
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(&check);
    let mut text = Zeroizing::new(String::with_capacity(
        PREFIX.len() + (bytes.len() * 4).div_ceil(3),
    ));
    text.push_str(PREFIX);
    encode_base64(&bytes, &mut text);
    text
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], InvalidPart> {
        if self.0.len() < n {
            return Err(InvalidPart::Truncated);
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], InvalidPart> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }
}

/// CRC-32/ISO-HDLC: reflected polynomial 0xEDB88320, initial and final value
/// all ones. Any error confined to 32 consecutive bits is detected.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for byte in *part {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

/// RFC 4648 §5, the alphabet the link-device code uses, without padding.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_base64(bytes: &[u8], out: &mut String) {
    for chunk in bytes.chunks(3) {
        let mut group = [0u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = (u32::from(group[0]) << 16) | (u32::from(group[1]) << 8) | u32::from(group[2]);
        group.zeroize();
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((bits >> (18 - 6 * i)) & 63) as usize]));
        }
    }
}

fn base64_value(c: u8) -> Option<u32> {
    Some(u32::from(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'-' => 62,
        b'_' => 63,
        _ => return None,
    }))
}

/// Strict: no padding, no length of the form 4k+1, and the unused low bits of
/// the last character must be zero, so each byte string has one spelling.
fn decode_base64(text: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Zeroizing::new(Vec::with_capacity(text.len() * 3 / 4));
    let mut bits = 0u32;
    let mut held = 0u32;
    for c in text {
        bits = (bits << 6) | base64_value(*c)?;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    (bits == 0).then_some(out)
}

#[cfg(test)]
mod tests;
