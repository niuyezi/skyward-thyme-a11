use crate::token::Token;
use anyhow::{bail, Context, Result};
use skyward_binder::driver::{Binder, Handle};
use skyward_binder::parcel::Parcel;
use skyward_binder::{service, status};

/// The phone's own key service, the only thing that can use a key the
/// hardware wrapped.
pub const SERVICE: &str = "android.hardware.security.keymint.IKeyMintDevice/default";

/// The service a phone whose system carries only the older kind of key
/// service offers instead of one of the newer kind: its key store hands out
/// one of the newer kind, built on the older one, which reads back the key
/// blobs that system wrote.
pub const COMPAT: &str = "android.security.compat";

/// What that service of the phone's key store is called in the terms its own
/// interface uses.
const COMPAT_INTERFACE: &str = "android.security.compat.IKeystoreCompatService";

/// Its first method: to have a key service of the newer kind.
const GET_KEY_MINT_DEVICE: u32 = 1;

/// The level of trust a phone's own secure world is.
const TRUSTED_ENVIRONMENT: i32 = 1;

const DEVICE: &str = "android.hardware.security.keymint.IKeyMintDevice";
const OPERATION: &str = "android.hardware.security.keymint.IKeyMintOperation";

const GET_HARDWARE_INFO: u32 = 1;
const UPGRADE_KEY: u32 = 6;
const CONVERT_STORAGE_KEY: u32 = 13;
const GET_KEY_CHARACTERISTICS: u32 = 14;
const BEGIN: u32 = 10;

/// The top of a tag says what kind of value it carries.
const TAG_KIND: i32 = -268_435_456;
const KIND_ULONG: i32 = 1_342_177_280;
const KIND_ULONG_REP: i32 = -1_610_612_736;
const KIND_DATE: i32 = 1_610_612_736;
const KIND_BYTES: i32 = -1_879_048_192;
const KIND_BIGNUM: i32 = -2_147_483_648;
const UPDATE: u32 = 2;
const FINISH: u32 = 3;
const ABORT: u32 = 4;

/// How long the nonce of an AES-GCM key is here.
pub(crate) const NONCE_BYTES: usize = 12;

/// The key service's way of saying the key was made under an older build of
/// the phone's own firmware and has to be renewed before it will be used.
const KEY_REQUIRES_UPGRADE: i32 = -62;

const PURPOSE_DECRYPT: i32 = 1;
const BLOCK_MODE_GCM: i32 = 32;
const PADDING_NONE: i32 = 1;

/// What a key parameter is tagged with. The high bits say which kind of
/// value follows, which is why the numbers look arbitrary.
const TAG_BLOCK_MODE: i32 = 536_870_916;
const TAG_PADDING: i32 = 536_870_918;
const TAG_MAC_LENGTH: i32 = 805_307_371;
const TAG_APPLICATION_ID: i32 = -1_879_047_591;
const TAG_NONCE: i32 = -1_879_047_191;

/// Which arm of a parameter's value is used.
const VALUE_PADDING_MODE: i32 = 3;
const VALUE_INTEGER: i32 = 11;
const VALUE_BLOB: i32 = 14;
const VALUE_BLOCK_MODE: i32 = 2;

/// The tag's value and which arm it is written as.
enum Value<'a> {
    Enum(i32, i32),
    Integer(i32),
    Blob(&'a [u8]),
}

fn parameter(p: &mut Parcel, tag: i32, value: Value) {
    // A run of parameters says each one is there, then writes it: how long
    // it is, so the far side can step over what it does not know, its tag,
    // and the arm its value is written as.
    p.i32(1);
    let start = p.here();
    p.i32(0);
    p.i32(tag);
    // The value is a structure of its own too, and says so the same way,
    // though it carries no length because only one arm of it is ever set.
    p.i32(1);
    match value {
        Value::Enum(arm, v) => {
            p.i32(arm);
            p.i32(v);
        }
        Value::Integer(v) => {
            p.i32(VALUE_INTEGER);
            p.i32(v);
        }
        Value::Blob(v) => {
            p.i32(VALUE_BLOB);
            p.blob(v);
        }
    }
    let size = (p.here() - start) as i32;
    p.fill(start, size);
}

/// The parameters a decryption is opened with: how the key is used, how
/// long its tag is, what it is bound to where it is bound to anything, and
/// the nonce it was encrypted under.
///
/// The purpose is the call's own first value and is never a parameter
/// here: naming it again is refused. What a key is bound to is named only
/// where there is something, because a binding to nothing named is not
/// the same to the secure world as none named at all. These are the
/// `begin` parameters only: a key is renewed with [`renewal_param_list`].
fn gcm_param_list<'a>(app_id: &'a [u8], nonce: &'a [u8]) -> Vec<(i32, Value<'a>)> {
    let mut list = vec![
        (TAG_BLOCK_MODE, Value::Enum(VALUE_BLOCK_MODE, BLOCK_MODE_GCM)),
        (TAG_PADDING, Value::Enum(VALUE_PADDING_MODE, PADDING_NONE)),
        (TAG_MAC_LENGTH, Value::Integer(128)),
    ];
    if !app_id.is_empty() {
        list.push((TAG_APPLICATION_ID, Value::Blob(app_id)));
    }
    list.push((TAG_NONCE, Value::Blob(nonce)));
    list
}

/// What a key is renewed with: what it is bound to, where it is bound to
/// anything, and nothing else. `upgradeKey` takes the application id (and
/// data), not the crypto parameters a decryption is opened with; the QTI
/// keymaster 4.0 HAL refused a renewal carrying them with
/// `INVALID_ARGUMENT` (-38), shown on an Android 13 phone 2026-12-22.
fn renewal_param_list<'a>(app_id: &'a [u8]) -> Vec<(i32, Value<'a>)> {
    let mut list = Vec::new();
    if !app_id.is_empty() {
        list.push((TAG_APPLICATION_ID, Value::Blob(app_id)));
    }
    list
}

/// Write a run of parameters, counted from the run itself. The count is
/// read by the far side before the parameters are, so a count one more
/// than what follows is a call it cannot read, refused as though the
/// parameters themselves were wrong.
fn write_params(call: &mut Parcel, list: &[(i32, Value<'_>)]) {
    call.i32(list.len() as i32);
    for (tag, value) in list {
        // `Value` is not copyable where it carries bytes; write it by
        // matching what it holds rather than moving it out of the list.
        match value {
            Value::Enum(arm, v) => parameter(call, *tag, Value::Enum(*arm, *v)),
            Value::Integer(v) => parameter(call, *tag, Value::Integer(*v)),
            Value::Blob(v) => parameter(call, *tag, Value::Blob(v)),
        }
    }
}

/// Hand over the note the secure world wrote when the user answered their
/// screen lock. A key guarded by the screen lock is refused without it.
fn vouched(p: &mut Parcel, note: &Token) {
    p.i32(1);
    let start = p.here();
    p.i32(0);
    p.i64(note.challenge);
    p.i64(note.user);
    p.i64(note.authenticator);
    p.i32(note.kind);
    // The time it was written is a non-null parcelable of its own: the
    // presence word comes first, then the structure's length and its field.
    p.i32(1);
    let when = p.here();
    p.i32(0);
    p.i64(note.when);
    let size = (p.here() - when) as i32;
    p.fill(when, size);
    p.blob(&note.mac);
    let size = (p.here() - start) as i32;
    p.fill(start, size);
}

/// What the phone says about its key hardware.
pub struct Hardware {
    pub version: i32,
    pub security_level: i32,
    pub name: String,
    pub author: String,
}

/// The key service the phone's key store hands out, built on the older kind
/// of key service and converting the newer kind's calls into the older
/// kind's. A system that carries only the older kind is reached this way,
/// and the blobs its own system wrote are read back through it.
fn device_of<'a>(binder: &'a Binder, compat: Handle<'_>) -> Result<Handle<'a>> {
    let mut call = Parcel::call(COMPAT_INTERFACE);
    call.i32(TRUSTED_ENVIRONMENT);
    let reply = compat.transact(GET_KEY_MINT_DEVICE, &call).context("ask the phone's key store for a key service")?;
    let mut read = reply.read();
    status::ok(&mut read).context("ask the phone's key store for a key service")?;
    match read.object().context("read the key service it named")? {
        Some(handle) => Handle::hold(binder, handle).context("hold the key service open"),
        None => bail!("the phone's key store named no key service"),
    }
}

/// The phone's key service of the newer kind, as this program talks to it.
pub struct KeyMintDevice<'a> {
    device: Handle<'a>,
}

impl<'a> KeyMintDevice<'a> {
    /// Reach the running key service, or say that none is. A phone whose
    /// system carries a service of the newer kind offers it under its own
    /// name; one whose system carries only the older kind has no such
    /// service, and its key store offers one built on the older kind.
    pub fn open(binder: &'a Binder) -> Result<KeyMintDevice<'a>> {
        let device = match service::find(binder, SERVICE)? {
            Some(device) => device,
            None => {
                let compat = service::find(binder, COMPAT)?.with_context(|| {
                    format!("{SERVICE} is not running and {COMPAT} offers no key service either; the phone's key service has to be started first")
                })?;
                device_of(binder, compat)?
            }
        };
        Ok(KeyMintDevice { device })
    }

    pub fn hardware(&self) -> Result<Hardware> {
        let reply = self.device.transact(GET_HARDWARE_INFO, &Parcel::call(DEVICE)).context("ask the key service about itself")?;
        let mut read = reply.read();
        status::ok(&mut read).context("ask the key service about itself")?;
        let end = read.structure()?;
        let info = Hardware {
            version: read.i32()?,
            security_level: read.i32()?,
            name: read.string()?,
            author: read.string()?,
        };
        read.go(end)?;
        Ok(info)
    }

    /// Turn a key that only the storage hardware can use into the form it
    /// takes for this start of the phone. The key itself never leaves the
    /// secure world: what comes back is wrapped again, for the hardware to
    /// unwrap as it reads and writes.
    pub fn ephemeral_storage_key(&self, key: &[u8]) -> Result<Vec<u8>> {
        match self.convert(key) {
            Err(e) if status::refused_with(&e) == Some(KEY_REQUIRES_UPGRADE) => {
                // As with a key that decrypts, the key is renewed for the
                // firmware running now, as Android's keystore2 renews one
                // for vold, and the one on disk is left as it is. A storage
                // key is bound to nothing that has to be given again.
                let renewed = self.upgrade(key, |call| call.i32(0)).context("renew the storage key for the firmware running now")?;
                self.convert(&renewed)
            }
            converted => converted,
        }
    }

    fn convert(&self, key: &[u8]) -> Result<Vec<u8>> {
        let mut call = Parcel::call(DEVICE);
        call.blob(key);
        let reply = self.device.transact(CONVERT_STORAGE_KEY, &call).context("make a storage key for this start")?;
        let mut read = reply.read();
        status::ok(&mut read).context("make a storage key for this start")?;
        read.blob().context("read the storage key")
    }

    /// What the key service says a key may be used for: each entry is a tag
    /// and the number or length that came with it.
    pub fn authorizations(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<(i32, i64)>> {
        let mut call = Parcel::call(DEVICE);
        call.blob(key_blob);
        call.blob(app_id);
        call.blob(&[]);
        let reply = self.device.transact(GET_KEY_CHARACTERISTICS, &call).context("ask what the key may be used for")?;
        let mut read = reply.read();
        status::ok(&mut read).context("ask what the key may be used for")?;
        let mut out = Vec::new();
        for _ in 0..read.i32()?.max(0) {
            let end = read.structure()?;
            read.i32().context("read which part of the phone holds the key")?;
            for _ in 0..read.i32()?.max(0) {
                let next = read.structure()?;
                let tag = read.i32()?;
                read.i32().context("read whether the tag has a value")?;
                read.i32().context("read which arm of the value is set")?;
                let value = match tag & TAG_KIND {
                    KIND_ULONG | KIND_ULONG_REP | KIND_DATE => read.i64()?,
                    KIND_BYTES | KIND_BIGNUM => read.blob()?.len() as i64,
                    _ => read.i32()? as i64,
                };
                out.push((tag, value));
                read.go(next)?;
            }
            read.go(end)?;
        }
        Ok(out)
    }

    /// Undo an AES-GCM encryption the key service did with `key_blob`. The
    /// service only hands back the plaintext when `app_id` is the one the
    /// key was made for, so a wrong secret fails here rather than yielding
    /// something that looks like a key. A key guarded by a screen lock
    /// takes the note the secure world wrote when it was answered.
    pub fn gcm_decrypt(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        let operation = match self.begin(key_blob, app_id, nonce, note) {
            Ok(operation) => operation,
            Err(e) if status::refused_with(&e) == Some(KEY_REQUIRES_UPGRADE) => {
                // The phone's firmware has moved on since this key was
                // made. Renewing it gives a key for the firmware running
                // now; the one on disk is left as it is, so nothing of the
                // phone's own is changed by reading it here.
                let renewed = self
                    .upgrade(key_blob, |call| Self::renew_params(call, app_id))
                    .context("renew the key for the firmware running now")?;
                self.begin(&renewed, app_id, nonce, note)?
            }
            Err(e) => return Err(e),
        };
        let mut out = self.update(&operation, body)?;
        out.extend_from_slice(&self.finish(&operation)?);
        Ok(out)
    }

    /// What the key service has to be told to use an AES-GCM key: how it is
    /// used, how long its tag is, what it is bound to, and the nonce it was
    /// encrypted under.
    ///
    /// What a key is bound to is named only where there is something: the
    /// secure world folds the binding into the key it unwraps the key blob
    /// with, and a binding to nothing named is not the same to it as none
    /// named at all, so naming an empty one leaves it unable to unwrap a
    /// key that was made bound to nothing.
    fn gcm_params(call: &mut Parcel, app_id: &[u8], nonce: &[u8]) {
        write_params(call, &gcm_param_list(app_id, nonce));
    }

    /// What the key service is told to renew a key: what the key is bound
    /// to, and nothing else (see [`renewal_param_list`]).
    fn renew_params(call: &mut Parcel, app_id: &[u8]) {
        write_params(call, &renewal_param_list(app_id));
    }

    /// Open a decryption with the key service and keep hold of it.
    fn begin(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], note: Option<&Token>) -> Result<Handle<'a>> {
        let mut call = Parcel::call(DEVICE);
        call.i32(PURPOSE_DECRYPT);
        call.blob(key_blob);
        Self::gcm_params(&mut call, app_id, nonce);
        // A key guarded by the screen lock takes the note the secure world
        // wrote when the user answered it; one that is not guarded takes
        // nothing, and is refused nothing for carrying a note either.
        // A key that asks for no note takes a call that carries none: an
        // empty one written out in full is not the same to the far side as
        // none at all, and is refused as one that does not check.
        match note {
            Some(note) => vouched(&mut call, note),
            None => call.none(),
        }

        // The decryption the service opens outlives the reply that named
        // it, so take a share of it before the reply's room goes back.
        let reply = self.device.transact(BEGIN, &call).context("start a decryption")?;
        let mut read = reply.read();
        status::ok(&mut read).context("start a decryption")?;
        read.structure().context("read what the key service answered")?;
        read.i64().context("read the decryption's challenge")?;
        let params = read.i32().context("read how many parameters the decryption came back with")?;
        for _ in 0..params.max(0) {
            let end = read.structure().context("read a parameter the decryption came back with")?;
            read.go(end)?;
        }
        match read.object().context("read the decryption the key service opened")? {
            Some(h) => Handle::hold(reply.binder(), h),
            None => anyhow::bail!("the key service opened no decryption"),
        }
    }

    /// A key for the firmware running now, from one made under an older
    /// build, asked for by whatever the code outside says the key is bound
    /// to: a diagnostic, which says whether a renewal the phone's own
    /// storage code would make goes through at all.
    pub fn upgrade_now(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<u8>> {
        self.upgrade(key_blob, |call| Self::renew_params(call, app_id))
    }


    /// A key for the firmware running now, from one made under an older
    /// build. What it is bound to has to be given again, as `params` write
    /// it, or the service cannot tell it is the right key.
    fn upgrade(&self, key_blob: &[u8], params: impl FnOnce(&mut Parcel)) -> Result<Vec<u8>> {
        let mut call = Parcel::call(DEVICE);
        call.blob(key_blob);
        params(&mut call);
        let reply = self.device.transact(UPGRADE_KEY, &call).context("renew the key")?;
        let mut read = reply.read();
        status::ok(&mut read).context("renew the key")?;
        read.blob().context("read the renewed key")
    }

    fn update(&self, operation: &Handle, input: &[u8]) -> Result<Vec<u8>> {
        let mut call = Parcel::call(OPERATION);
        call.blob(input);
        call.none();
        call.none();
        let reply = operation.transact(UPDATE, &call).context("feed the decryption")?;
        let mut read = reply.read();
        status::ok(&mut read).context("feed the decryption")?;
        read.blob().context("read what the decryption gave back")
    }

    fn finish(&self, operation: &Handle) -> Result<Vec<u8>> {
        let mut call = Parcel::call(OPERATION);
        call.opt_blob(None);
        call.opt_blob(None);
        call.none();
        call.none();
        call.opt_blob(None);
        let reply = operation.transact(FINISH, &call).context("close the decryption")?;
        let mut read = reply.read();
        status::ok(&mut read).context("close the decryption, which is where a wrong key is refused")?;
        read.blob().context("read what the decryption ended with")
    }

    fn abort(&self, operation: &Handle) -> Result<()> {
        let reply = operation.transact(ABORT, &Parcel::call(OPERATION)).context("drop the decryption")?;
        status::ok(&mut reply.read()).context("drop the decryption")
    }

    /// Whether the secure world will unwrap the key at all: a decryption is
    /// opened on it under a nonce of nothing and dropped again, which reads
    /// nothing and changes nothing. It tells a key the secure world cannot
    /// unwrap, as one made under another build or bound to something not
    /// given back to it is, apart from one that merely decrypts to nothing.
    pub fn usable(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        let operation = self.begin(key_blob, app_id, &[0; NONCE_BYTES], None)?;
        self.abort(&operation)
    }
}

/// The phone's key service, whichever kind it has: KeyMint, which Android
/// 12 and later carry, reached through the service directory, or Keymaster,
/// which Android 11 and earlier carry, reached as a hardware service. Both
/// do the same work for this program, so the two are told apart here and
/// nowhere else.
pub enum KeyMint<'a> {
    Newer(KeyMintDevice<'a>),
    Older(crate::keymaster::Keymaster<'a>),
}

impl<'a> KeyMint<'a> {
    /// Reach the running key service: the newer kind through `binder` where
    /// the phone has one, the older kind through `hardware` otherwise. Say
    /// so where neither is running.
    pub fn open(binder: &'a Binder, hardware: &'a Binder) -> Result<KeyMint<'a>> {
        // The newer kind registers with the service directory, so a phone
        // that has it answers for its name there. A phone whose system has
        // only the older kind answers for its key store's name instead,
        // which hands out a service of the newer kind built on the older
        // one. The older kind itself is a hardware service and registers
        // with neither.
        if service::declared(binder, SERVICE)? || service::find(binder, SERVICE)?.is_some() || service::find(binder, COMPAT)?.is_some() {
            return Ok(KeyMint::Newer(KeyMintDevice::open(binder)?));
        }
        Ok(KeyMint::Older(crate::keymaster::Keymaster::open(hardware)?))
    }

    /// Reach the running key service without agreeing the shared HMAC key
    /// first, for the diagnostic that tells apart a service turning away
    /// every blob because the agreement went wrong from one turning them
    /// away for another reason.
    pub fn open_without_agreement(binder: &'a Binder, hardware: &'a Binder) -> Result<KeyMint<'a>> {
        if service::declared(binder, SERVICE)? || service::find(binder, SERVICE)?.is_some() || service::find(binder, COMPAT)?.is_some() {
            return Ok(KeyMint::Newer(KeyMintDevice::open(binder)?));
        }
        Ok(KeyMint::Older(crate::keymaster::Keymaster::open_without_agreement(hardware)?))
    }

    pub fn hardware(&self) -> Result<Hardware> {
        match self {
            KeyMint::Newer(k) => k.hardware(),
            KeyMint::Older(k) => k.hardware(),
        }
    }

    /// Which kind of key service was reached, for the log. The newer kind
    /// is reached directly where the phone declares it and through the
    /// key store's compat service where the vendor side carries only the
    /// older kind; the two are not told apart here, and the log says no
    /// more than this.
    pub fn kind_said(&self) -> &'static str {
        match self {
            KeyMint::Newer(_) => "AIDL KeyMint, direct or through keystore2 compat",
            KeyMint::Older(_) => "HIDL keymaster",
        }
    }

    pub fn ephemeral_storage_key(&self, key: &[u8]) -> Result<Vec<u8>> {
        match self {
            KeyMint::Newer(k) => k.ephemeral_storage_key(key),
            KeyMint::Older(k) => k.ephemeral_storage_key(key),
        }
    }

    pub fn authorizations(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<(i32, i64)>> {
        match self {
            KeyMint::Newer(k) => k.authorizations(key_blob, app_id),
            KeyMint::Older(k) => k.authorizations(key_blob, app_id),
        }
    }

    /// Ask the older key service to make a key of nothing, which says
    /// whether a call with parameters is understood at all.
    pub fn probe_make_key(&self) -> Result<i32> {
        match self {
            KeyMint::Older(k) => k.probe_make_key(),
            KeyMint::Newer(_) => bail!("the probe is for the older key service"),
        }
    }

    /// Open a decryption with a key naming what it is bound to one way, which
    /// says which way the phone's own storage code wrote the binding.
    pub fn probe_binding(&self, key_blob: &[u8], nonce: &[u8], bindings: &[(i32, Vec<u8>)]) -> Result<i32> {
        match self {
            KeyMint::Older(k) => k.probe_binding(key_blob, nonce, bindings),
            KeyMint::Newer(_) => bail!("the probe is for the older key service"),
        }
    }


    pub fn gcm_decrypt(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        match self {
            KeyMint::Newer(k) => k.gcm_decrypt(key_blob, app_id, nonce, body, note),
            KeyMint::Older(k) => k.gcm_decrypt(key_blob, app_id, nonce, body, note),
        }
    }

    /// A key for the firmware running now, from one made under an older
    /// build, asked for by whatever the code outside says the key is bound
    /// to: a diagnostic.
    pub fn upgrade_now(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<u8>> {
        match self {
            KeyMint::Newer(k) => k.upgrade_now(key_blob, app_id),
            KeyMint::Older(_) => bail!("renewing a key is for the newer key service"),
        }
    }

    /// Open a decryption with a key the service has just made and with the
    /// one the phone kept, to tell a refusal of the call from a refusal of
    /// the key.
    pub fn selftest(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        match self {
            KeyMint::Older(k) => k.selftest(key_blob, app_id),
            KeyMint::Newer(_) => bail!("the trial is for the older key service"),
        }
    }

    pub fn usable(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        match self {
            KeyMint::Newer(k) => k.usable(key_blob, app_id),
            KeyMint::Older(k) => k.usable(key_blob, app_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag a purpose would carry, which a decryption's parameters
    /// must never hold: the purpose is the call's first value.
    const TAG_PURPOSE: i32 = 536_870_913;

    fn tags(list: &[(i32, Value<'_>)]) -> Vec<i32> {
        list.iter().map(|(tag, _)| *tag).collect()
    }

    #[test]
    fn a_decryption_names_its_binding_and_nonce_and_no_purpose() {
        let list = gcm_param_list(b"bound", &[7; NONCE_BYTES]);
        assert_eq!(tags(&list), [TAG_BLOCK_MODE, TAG_PADDING, TAG_MAC_LENGTH, TAG_APPLICATION_ID, TAG_NONCE]);
        assert!(!tags(&list).contains(&TAG_PURPOSE));
    }

    #[test]
    fn an_unbound_key_names_no_binding() {
        let list = gcm_param_list(&[], &[7; NONCE_BYTES]);
        assert_eq!(tags(&list), [TAG_BLOCK_MODE, TAG_PADDING, TAG_MAC_LENGTH, TAG_NONCE]);
    }

    #[test]
    fn a_renewal_carries_its_binding_and_no_crypto_parameter() {
        assert!(renewal_param_list(&[]).is_empty(), "an unbound key has nothing to name");
        assert_eq!(tags(&renewal_param_list(b"bound")), [TAG_APPLICATION_ID]);
        for list in [renewal_param_list(&[]), renewal_param_list(b"bound")] {
            let list = tags(&list);
            assert!(!list.contains(&TAG_NONCE), "a renewal with a nonce is refused");
            assert!(!list.contains(&TAG_BLOCK_MODE) && !list.contains(&TAG_MAC_LENGTH) && !list.contains(&TAG_PADDING), "a renewal carries no crypto parameter");
            assert!(!list.contains(&TAG_PURPOSE));
        }
    }

    #[test]
    fn a_note_is_written_with_its_presence_word_and_nested_time_structure() {
        let note = Token { challenge: 7, user: 9, authenticator: 11, kind: 1, when: 1_700_000_000_000, mac: vec![0xAB; 32] };
        let mut call = Parcel::default();
        vouched(&mut call, &note);
        let mut r = skyward_binder::parcel::Reader::new(call.bytes());
        assert_eq!(r.i32().unwrap(), 1, "the nullable token is present");
        let end = r.structure().unwrap();
        assert_eq!(r.i64().unwrap(), 7);
        assert_eq!(r.i64().unwrap(), 9);
        assert_eq!(r.i64().unwrap(), 11);
        assert_eq!(r.i32().unwrap(), 1);
        let time_end = r.structure().unwrap();
        assert_eq!(time_end - r.here(), 8, "the non-null timestamp carries its presence word before its length");
        assert_eq!(r.i64().unwrap(), 1_700_000_000_000);
        r.go(time_end).unwrap();
        assert_eq!(r.blob().unwrap(), vec![0xAB; 32]);
        assert_eq!(r.here(), end);
        assert_eq!(r.here(), call.bytes().len());
    }

    #[test]
    fn the_count_written_is_the_number_of_parameters_written() {
        for list in [gcm_param_list(&b"bound"[..], &[7; NONCE_BYTES]), renewal_param_list(&b"bound"[..]), renewal_param_list(&[])] {
            let mut call = Parcel::default();
            write_params(&mut call, &list);
            let count = i32::from_le_bytes(call.bytes()[..4].try_into().unwrap());
            assert_eq!(count as usize, list.len());
        }
    }
}
