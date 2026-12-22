//! The phone's key service of the older kind, a hardware service: the
//! Keymaster that Android 11 and earlier carry, where Android 12 and later
//! carry KeyMint. The two do the same work for this program — unwrap a key
//! the storage hardware holds and undo an AES-GCM encryption it made — but
//! they are reached and laid out differently: KeyMint registers with the
//! service directory and speaks the newer parcel, while Keymaster is a
//! hardware service reached over hwbinder, and every call to it carries its
//! version in the interface name and lays its values out in the older HIDL
//! message.
//!
//! Only the parts this program uses are here: what the phone says about its
//! key hardware, what a key may be used for, opening a decryption and
//! feeding it, renewing a key the running firmware has outgrown, and the
//! note a screen lock leaves for a key it guards.

use crate::keymint::{Hardware, NONCE_BYTES};
use crate::token::Token;
use anyhow::{bail, Context, Result};
use skyward_binder::driver::{Binder, Handle};
use skyward_binder::hidl::{self, Answer, Message};

/// The interface, by the version that also carries the methods the others
/// added. Each call is made under the name of the version that introduced
/// the method, which the service checks.
pub const HARDWARE_SERVICE: &str = "android.hardware.keymaster@4.0::IKeymasterDevice";
const INSTANCE: &str = "default";

/// The methods, numbered in the order the interface declares them. The
/// later versions append to this, so these numbers hold for every one.
const GET_HARDWARE_INFO: u32 = 1;
const GET_HMAC_SHARING_PARAMETERS: u32 = 2;
const COMPUTE_SHARED_HMAC: u32 = 3;
const GET_KEY_CHARACTERISTICS: u32 = 9;
const EXPORT_KEY: u32 = 10;
const UPGRADE_KEY: u32 = 12;
const GENERATE_KEY: u32 = 6;
const BEGIN: u32 = 16;
const UPDATE: u32 = 17;
const FINISH: u32 = 18;
const ABORT: u32 = 19;

/// How a key is asked to be given out: as raw bytes, which is how a
/// symmetric key the storage hardware reads comes back.
const KEY_FORMAT_RAW: u32 = 3;

/// The key service's way of saying the key was made under an older build of
/// the phone's own firmware and has to be renewed before it will be used.
const KEY_REQUIRES_UPGRADE: i32 = -62;

/// What a key is used for, and how, in the values the tags carry.
const PURPOSE_DECRYPT: i32 = 1;
const BLOCK_MODE_GCM: i32 = 32;
const PADDING_NONE: i32 = 1;
const ALGORITHM_AES: i32 = 32;

/// What a key parameter is tagged with. The high bits say which kind of
/// value follows. These are the same tags KeyMint uses, by the same
/// numbers, because both were carried over from Keymaster 3 unchanged.
const TAG_PURPOSE: i32 = 536_870_913;
const TAG_ALGORITHM: i32 = 268_435_458;
const TAG_KEY_SIZE: i32 = 805_306_371;
const TAG_MIN_MAC_LENGTH: i32 = 805_306_376;
const TAG_BLOCK_MODE: i32 = 536_870_916;
const TAG_PADDING: i32 = 536_870_918;
const TAG_MAC_LENGTH: i32 = 805_307_371;
pub const TAG_APPLICATION_ID: i32 = -1_879_047_591;
pub const TAG_APPLICATION_DATA: i32 = -1_879_047_492;
const TAG_NONCE: i32 = -1_879_047_191;

/// The tag's value: a number, or bytes carried beside the union. The tag
/// alone says which of the two follows, so no arm is named.
enum Value<'a> {
    Integer(i32),
    Blob(&'a [u8]),
}

/// How a `KeyParameter` lies in memory, the way HIDL lays the structure
/// out: the tag, then padding to the eight-byte boundary the union sits
/// on, the union of the older kind, then a `vec<uint8_t>` blob with its
/// pointer first. Where the blob points lives apart, as an object of its
/// own inside this one.
const TAG_POS: usize = 0;
const UNION_POS: usize = 8;
const BLOB_VEC_POS: usize = 16;
const KEY_PARAMETER_BYTES: usize = 32;

/// A key parameter's cell and the bytes its blob points at. The blob's
/// pointer field is left at nothing; whoever writes the parameters apart
/// points it at the object that holds the blob.
fn parameter_blob(tag: i32, value: &Value<'_>) -> ([u8; KEY_PARAMETER_BYTES], Vec<u8>) {
    let mut cell = [0u8; KEY_PARAMETER_BYTES];
    cell[TAG_POS..TAG_POS + 4].copy_from_slice(&tag.to_le_bytes());
    let blob = match value {
        Value::Integer(v) => {
            cell[UNION_POS..UNION_POS + 4].copy_from_slice(&v.to_le_bytes());
            Vec::new()
        }
        Value::Blob(v) => v.to_vec(),
    };
    (cell, blob)
}

/// Write a run of key parameters as a `vec<KeyParameter>`: the vector's
/// frame, the array of its elements, then one object per element for the
/// blob that element carries. The blob is written for every element, empty
/// or not, because the far side reads one for every element.
fn parameters(m: &mut Message, list: &[(i32, Value<'_>)]) {
    let count = list.len() as u32;
    let mut data = Vec::with_capacity(count as usize * KEY_PARAMETER_BYTES);
    let mut blobs: Vec<Vec<u8>> = Vec::with_capacity(count as usize);
    for (tag, value) in list {
        let (cell, blob) = parameter_blob(*tag, value);
        data.extend_from_slice(&cell);
        blobs.push(blob);
    }
    let children: Vec<(usize, &[u8])> = blobs
        .iter()
        .enumerate()
        .map(|(i, blob)| (i * KEY_PARAMETER_BYTES + BLOB_VEC_POS, blob.as_slice()))
        .collect();
    m.vec_with(count, &mut data, &children);
}

/// The parameters a decryption is opened with, as the phone's own storage
/// code names them: the block mode, the mac length, the padding, what the
/// key is bound to where it is bound to anything, and the nonce. The
/// purpose is the call's own first value and is refused as a parameter,
/// so it is never in this list. These are the `begin` parameters only: a
/// key is renewed with [`renewal_param_list`].
fn gcm_param_list<'a>(app_id: &'a [u8], nonce: &'a [u8]) -> Vec<(i32, Value<'a>)> {
    let mut list = vec![
        (TAG_BLOCK_MODE, Value::Integer(BLOCK_MODE_GCM)),
        (TAG_MAC_LENGTH, Value::Integer(128)),
        (TAG_PADDING, Value::Integer(PADDING_NONE)),
    ];
    if !app_id.is_empty() {
        list.push((TAG_APPLICATION_ID, Value::Blob(app_id)));
    }
    list.push((TAG_NONCE, Value::Blob(nonce)));
    list
}

/// What a key is renewed with: what it is bound to, where it is bound to
/// anything, and nothing else. `upgradeKey` takes the application id (and
/// data), not the crypto parameters a decryption is opened with: the QTI
/// keymaster 4.0 HAL refused a renewal carrying them with
/// `INVALID_ARGUMENT` (-38), shown on an Android 13 phone 2026-12-22,
/// where the phone's own storage code renews the same key without them.
fn renewal_param_list<'a>(app_id: &'a [u8]) -> Vec<(i32, Value<'a>)> {
    let mut list = Vec::new();
    if !app_id.is_empty() {
        list.push((TAG_APPLICATION_ID, Value::Blob(app_id)));
    }
    list
}

/// Read the elements of a `vec<KeyParameter>` whose array has just been
/// taken, along with the blob each element carries. The blob is written for
/// every element, empty or not, so one address follows per element.
///
/// What is answered is each element's tag and the number it carries, or,
/// for a blob, how long it is, which is all this program reads of a key's
/// authorizations.
fn elements(read: &mut Answer, count: usize, cells: &[u8]) -> Result<Vec<(i32, i64)>> {
    if cells.len() < count * KEY_PARAMETER_BYTES {
        bail!("the key service said it answered {count} parameters in {} bytes", cells.len());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let cell = &cells[i * KEY_PARAMETER_BYTES..(i + 1) * KEY_PARAMETER_BYTES];
        let tag = i32::from_le_bytes(cell[TAG_POS..TAG_POS + 4].try_into().expect("four bytes"));
        let number = i32::from_le_bytes(cell[UNION_POS..UNION_POS + 4].try_into().expect("four bytes")) as i64;
        let blob = read.pointed().context("read the blob a parameter carries")?;
        out.push((tag, if blob.is_empty() { number } else { blob.len() as i64 }));
    }
    Ok(out)
}

/// Read a `vec<KeyParameter>` the key service answered with as a value of
/// its own: the frame saying where the elements lie and how many there are,
/// then the elements' array.
fn answered_parameters(read: &mut Answer) -> Result<Vec<(i32, i64)>> {
    let (count, cells) = read.run().context("read the parameters a key answered with")?;
    elements(read, count, cells)
}

/// Read a `KeyCharacteristics` the key service answered with: the list the
/// software enforces and the list the secure world enforces, each written as
/// a vec of its own, and each element's blob read after its list.
fn characteristics(read: &mut Answer) -> Result<Vec<(i32, i64)>> {
    let mut out = Vec::new();
    for _ in 0..2 {
        let (count, cells) = read.run().context("read a list of what a key may be used for")?;
        out.extend(elements(read, count, cells)?);
    }
    Ok(out)
}

/// How a `HardwareAuthToken` lies in memory: three eight-byte numbers, the
/// authenticator type in a word of its own, padding to the eight the
/// timestamp sits on, then a `vec<uint8_t>` mac with its pointer first.
const HAT_CHALLENGE_POS: usize = 0;
const HAT_USER_POS: usize = 8;
const HAT_AUTHENTICATOR_POS: usize = 16;
const HAT_KIND_POS: usize = 24;
const HAT_TIMESTAMP_POS: usize = 32;
const HAT_MAC_VEC_POS: usize = 40;
const HAT_BYTES: usize = 56;

/// Hand over the note the secure world wrote when the user answered their
/// screen lock. A key guarded by the screen lock is refused without it. An
/// empty note is written as an empty token, which a key that is not guarded
/// takes and is refused nothing for carrying.
///
/// The mac is a vec whether it holds anything or not, and the far side
/// reads one for it either way: a token written without one leaves the far
/// side reading past the end of the call. So an empty mac is written as a
/// vec of nothing rather than left out.
fn vouched(m: &mut Message, note: Option<&Token>) {
    let mut cell = [0u8; HAT_BYTES];
    let mac: Vec<u8>;
    if let Some(note) = note {
        cell[HAT_CHALLENGE_POS..HAT_CHALLENGE_POS + 8].copy_from_slice(&(note.challenge as u64).to_le_bytes());
        cell[HAT_USER_POS..HAT_USER_POS + 8].copy_from_slice(&(note.user as u64).to_le_bytes());
        cell[HAT_AUTHENTICATOR_POS..HAT_AUTHENTICATOR_POS + 8].copy_from_slice(&(note.authenticator as u64).to_le_bytes());
        cell[HAT_KIND_POS..HAT_KIND_POS + 4].copy_from_slice(&note.kind.to_le_bytes());
        cell[HAT_TIMESTAMP_POS..HAT_TIMESTAMP_POS + 8].copy_from_slice(&(note.when as u64).to_le_bytes());
        mac = note.mac.to_vec();
    } else {
        mac = Vec::new();
    }
    let children = [(HAT_MAC_VEC_POS, mac.as_slice())];
    m.object_with(&mut cell, &children);
}

/// How a `VerificationToken` lies in memory: the operation handle, the
/// secure world's own time, a `vec<KeyParameter>` of what it verified, the
/// security level in a word of its own, padding, then a `vec<uint8_t>` mac.
const VT_CHALLENGE_POS: usize = 0;
const VT_TIMESTAMP_POS: usize = 8;
const VT_PARAMETERS_POS: usize = 16;
const VT_LEVEL_POS: usize = 32;
const VT_MAC_VEC_POS: usize = 40;
const VT_BYTES: usize = 56;

/// Hand over the token that proves another key service verified something.
/// None of it is asked for here, and a token of nothing is written as one of
/// nothing: every number at nothing and both of its vectors empty. The far
/// side reads both vectors whether they hold anything or not.
fn verified(m: &mut Message) {
    let mut cell = [0u8; VT_BYTES];
    let empty: &[u8] = &[];
    let children = [(VT_PARAMETERS_POS, empty), (VT_MAC_VEC_POS, empty)];
    m.object_with(&mut cell, &children);
}

/// The phone's key service of the older kind, as this program talks to it.
pub struct Keymaster<'a> {
    device: Handle<'a>,
}

impl<'a> Keymaster<'a> {
    /// Reach the running key service, or say that none is. Before anything
    /// else is asked of it, the shared HMAC key it proves its answers with
    /// is agreed with it: the phone's own storage code does this once
    /// before it uses the service, and a key service that is asked to work
    /// before the agreement is done refuses what it is asked for.
    pub fn open(hardware: &'a Binder) -> Result<Keymaster<'a>> {
        let device = hidl::find(hardware, HARDWARE_SERVICE, INSTANCE)?
            .with_context(|| format!("{HARDWARE_SERVICE} is not running; the phone's key service has to be started first"))?;
        let opened = Keymaster { device };
        opened.agree().context("agree the shared key with the key service")?;
        Ok(opened)
    }

    /// Reach the running key service without agreeing the shared HMAC key
    /// first. Only a diagnostic asks for this, to tell apart a service that
    /// turns away every blob because the agreement went wrong from one that
    /// turns them away for another reason.
    pub fn open_without_agreement(hardware: &'a Binder) -> Result<Keymaster<'a>> {
        let device = hidl::find(hardware, HARDWARE_SERVICE, INSTANCE)?
            .with_context(|| format!("{HARDWARE_SERVICE} is not running; the phone's key service has to be started first"))?;
        Ok(Keymaster { device })
    }

    /// How a `HmacSharingParameters` lies in memory: a `vec<uint8_t>` seed
    /// with its pointer first, then a nonce of thirty-two bytes.
    const HMAC_SEED_VEC_POS: usize = 0;
    const HMAC_NONCE_POS: usize = 16;
    const HMAC_BYTES: usize = 48;

    /// Agree the shared HMAC key with the key service, the way the phone's
    /// own storage code does: ask it for its sharing parameters, then hand
    /// them back and take the check word it answers with. The check word
    /// itself is not kept — what matters is that the service has worked the
    /// shared key out by the end of the call.
    fn agree(&self) -> Result<()> {
        let mut call = Message::call(HARDWARE_SERVICE);
        let reply = self.device.transact(GET_HMAC_SHARING_PARAMETERS, &call)
            .context("ask the key service for its sharing parameters")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("ask the key service for its sharing parameters")?;
        let code = read.i32().context("read how the key service took the ask")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        // The answer is the parameters as a structure of their own: an
        // address for the structure, then one for the seed it carries.
        let cells = read.pointed().context("read the sharing parameters")?;
        if cells.len() < Self::HMAC_BYTES {
            bail!("the key service answered {} sharing bytes", cells.len());
        }
        let seed = read.pointed().context("read the seed the parameters carry")?.to_vec();
        let nonce = cells[Self::HMAC_NONCE_POS..Self::HMAC_BYTES].to_vec();
        // Hand the parameters back as a vec of the one structure: the seed
        // as a vec inside it, the nonce as the thirty-two plain bytes it is.
        let mut cell = vec![0u8; Self::HMAC_BYTES];
        cell[Self::HMAC_NONCE_POS..Self::HMAC_BYTES].copy_from_slice(&nonce);
        let children = [(Self::HMAC_SEED_VEC_POS, seed.as_slice())];
        let mut call = Message::call(HARDWARE_SERVICE);
        call.vec_with(1, &mut cell, &children);
        let reply = self.device.transact(COMPUTE_SHARED_HMAC, &call)
            .context("agree the shared key with the key service")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("agree the shared key with the key service")?;
        let code = read.i32().context("read how the key service took the agreement")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        // The check word is read past it, to see the call came to its end.
        let check = read.blob().context("read the check word the agreement answered")?;
        eprintln!("agree: seed {} bytes, nonce {} bytes, check word {} bytes", seed.len(), nonce.len(), check.len());
        Ok(())
    }

    /// Ask the key service about itself. This call answers no error code of
    /// its own: the level, the name and the author are the whole of it.
    pub fn hardware(&self) -> Result<Hardware> {
        let call = Message::call(HARDWARE_SERVICE);
        let reply = self.device.transact(GET_HARDWARE_INFO, &call).context("ask the key service about itself")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("ask the key service about itself")?;
        let level = read.i32().context("read the security level")?;
        let name = read.text().context("read the key service's name")?;
        let author = read.text().context("read the key service's author")?;
        Ok(Hardware { version: 4, security_level: level, name, author })
    }

    /// The form of a storage key that lasts until the phone is started
    /// again: the key service unwraps the key blob the phone keeps and
    /// hands back what the storage hardware reads it through, wrapped for
    /// this start only. Android 11's own storage code names this the
    /// ephemeral wrapped key, and asks for it under `KeyFormat::RAW`, with
    /// nothing bound to the request; what comes back is at most 128 bytes,
    /// which is all the storage hardware's mapping takes.
    pub fn ephemeral_storage_key(&self, key: &[u8]) -> Result<Vec<u8>> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.u32(KEY_FORMAT_RAW);
        call.bytes(key);
        call.bytes(&[]);
        call.bytes(&[]);
        let reply = self.device.transact(EXPORT_KEY, &call).context("unwrap the storage key for this start")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("unwrap the storage key for this start")?;
        let code = read.i32().context("read how the key service took the export")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        Ok(read.blob().context("read the key wrapped for this start")?.to_vec())
    }

    /// What the key service says a key may be used for: each entry is a tag
    /// and the number or length that came with it. The call names who is
    /// asking and what the key is bound to, and the binding is the third of
    /// them: a key bound to a directory is described only to a caller that
    /// names it.
    pub fn authorizations(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<(i32, i64)>> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.bytes(key_blob);
        call.bytes(&[]);
        call.bytes(app_id);
        let reply = self.device.transact(GET_KEY_CHARACTERISTICS, &call).context("ask what the key may be used for")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("ask what the key may be used for")?;
        let code = read.i32().context("read how the key service took the call")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        // The answer is a KeyCharacteristics: the list the software enforces
        // and the list the secure world enforces, each a vec of its own.
        characteristics(&mut read)
    }

    /// Undo an AES-GCM encryption the key service did with `key_blob`.
    ///
    /// The phone's own storage code names the mac length and, where the key
    /// is bound to one, the application id; a secure world that keeps the
    /// key itself bound to neither refuses both, so the decryption is
    /// opened again without them rather than failing outright. The order is
    /// the one the phone's storage code uses, its own parameters last.
    pub fn gcm_decrypt(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        let operation = self.open_any(key_blob, app_id, nonce, note)?;
        let mut out = self.update(operation, body)?;
        out.extend_from_slice(&self.finish(operation)?);
        Ok(out)
    }

    /// Open the decryption with the parameters the phone's own storage code
    /// names, and, where the key is not bound to an application id, once more
    /// without one: a bound key is refused without its id, and a key that is
    /// bound to nothing is refused a call that names an id it never had.
    fn open_any(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], note: Option<&Token>) -> Result<u64> {
        match self.open_decryption(key_blob, app_id, nonce, note) {
            Err(refused) if !app_id.is_empty() => self.open_decryption(key_blob, &[], nonce, note).or(Err(refused)),
            other => other,
        }
    }

    /// Open the decryption, renewing the key first where the running
    /// firmware has outgrown the blob the phone kept.
    fn open_decryption(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], note: Option<&Token>) -> Result<u64> {
        match self.begin(key_blob, app_id, nonce, note) {
            Ok(operation) => Ok(operation),
            Err(e) if refused_with(&e) == Some(KEY_REQUIRES_UPGRADE) => {
                let renewed = self.upgrade(key_blob, app_id, note).context("renew the key for the firmware running now")?;
                self.begin(&renewed, app_id, nonce, note)
            }
            Err(e) => Err(e),
        }
    }

    /// What the key service has to be told to use an AES-GCM key, as the
    /// phone's own storage code names them: the block mode, the mac length,
    /// the padding, what the key is bound to where it is bound to anything,
    /// and the nonce. The purpose is the call's own first value and is
    /// refused as a parameter.
    fn gcm_params(m: &mut Message, app_id: &[u8], nonce: &[u8]) {
        parameters(m, &gcm_param_list(app_id, nonce));
    }

    /// What `upgradeKey` is told: what the key is bound to, and nothing
    /// else. The crypto parameters a decryption is opened with do not
    /// belong in a renewal (see [`renewal_param_list`]).
    fn upgrade_params(m: &mut Message, app_id: &[u8]) {
        parameters(m, &renewal_param_list(app_id));
    }

    /// Open a decryption with the phone's key naming what it is bound to as
    /// `bindings` says, and give back the code the key service answered with:
    /// the way it is bound shows as the one that is not refused as an
    /// invalid blob.
    pub fn probe_binding(&self, key_blob: &[u8], nonce: &[u8], bindings: &[(i32, Vec<u8>)]) -> Result<i32> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.i32(PURPOSE_DECRYPT);
        call.bytes(key_blob);
        let mut list = vec![
            (TAG_BLOCK_MODE, Value::Integer(BLOCK_MODE_GCM)),
            (TAG_PADDING, Value::Integer(PADDING_NONE)),
            (TAG_MAC_LENGTH, Value::Integer(128)),
        ];
        for (tag, value) in bindings {
            if !value.is_empty() {
                list.push((*tag, Value::Blob(value)));
            }
        }
        list.push((TAG_NONCE, Value::Blob(nonce)));
        parameters(&mut call, &list);
        vouched(&mut call, None);
        let reply = self.device.transact(BEGIN, &call).with_context(|| format!("start a decryption ({bindings:?})"))?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("start a decryption")?;
        read.i32().context("read how the key service took the start")
    }

    /// Ask the key service to make a key of nothing: no algorithm, no
    /// size, no purpose. Such a key is refused, and the code it is refused
    /// with says whether the call itself was understood: a code of the key
    /// service's own means the parameters were read, where a call the
    /// driver turns away means they were not.
    pub fn probe_make_key(&self) -> Result<i32> {
        let mut call = Message::call(HARDWARE_SERVICE);
        let mut nothing: [u8; 0] = [];
        call.vec_with(0, &mut nothing[..], &[]);
        let reply = self.device.transact(GENERATE_KEY, &call).with_context(|| format!("make a key of nothing (call {})", call.dump()))?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("make a key of nothing")?;
        read.i32().context("read how the key service took making a key")
    }

    /// A key to try the way calls are written against: one this program asks
    /// the service to make, whose blob nothing else has ever seen. A call
    /// that works with it says the call itself is laid out right, and that a
    /// refusal of the phone's own key is about that key.
    fn make_aes_key(&self) -> Result<Vec<u8>> {
        let list = [
            (TAG_PURPOSE, Value::Integer(PURPOSE_DECRYPT)),
            (TAG_ALGORITHM, Value::Integer(ALGORITHM_AES)),
            (TAG_KEY_SIZE, Value::Integer(128)),
            (TAG_BLOCK_MODE, Value::Integer(BLOCK_MODE_GCM)),
            (TAG_PADDING, Value::Integer(PADDING_NONE)),
            (TAG_MIN_MAC_LENGTH, Value::Integer(128)),
        ];
        let mut call = Message::call(HARDWARE_SERVICE);
        parameters(&mut call, &list);
        let reply = self.device.transact(GENERATE_KEY, &call).context("make a key to try the calls against")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("make a key to try the calls against")?;
        let code = read.i32().context("read how the key service took making a key")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        // The answer is the key itself, then what it may be used for.
        let made = read.blob().context("read the key that was made")?.to_vec();
        match characteristics(&mut read) {
            Ok(used_for) => println!("the key that was made may be used for {} things", used_for.len()),
            Err(e) => println!("what the key that was made may be used for: {e:#}"),
        }
        Ok(made)
    }

    /// Open a decryption with a key the service has just made, then with the
    /// key the phone kept, naming an application id in each case and not,
    /// and say what came of each. What is answered says whether a refusal is
    /// about the call or about the key.
    pub fn selftest(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        let made = self.make_aes_key()?;
        println!("made a key of {} bytes", made.len());
        let nonce = [0u8; NONCE_BYTES];
        let tries: [(&str, &[u8], &[u8]); 4] = [
            ("the key just made, no name", &made, &[]),
            ("the key just made, with the name", &made, app_id),
            ("the phone's key, no name", key_blob, &[]),
            ("the phone's key, with the name", key_blob, app_id),
        ];
        for (what, blob, id) in tries {
            match self.begin(blob, id, &nonce, None) {
                Ok(operation) => println!("{what}: opened, the operation is {operation}"),
                Err(e) => match refused_with(&e) {
                    Some(code) => println!("{what}: {}", fault(code)),
                    None => println!("{what}: {e}"),
                },
            }
        }
        Ok(())
    }

    /// Open a decryption with the key service. The operation is a number the
    /// key service names, not an object of its own: every later call on it
    /// goes to the same service and carries the number as a plain value.
    fn begin(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], note: Option<&Token>) -> Result<u64> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.i32(PURPOSE_DECRYPT);
        call.bytes(key_blob);
        Self::gcm_params(&mut call, app_id, nonce);
        vouched(&mut call, note);
        let reply = self.device.transact(BEGIN, &call).with_context(|| format!("start a decryption (call {})", call.dump()))?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("start a decryption")?;
        let code = read.i32().context("read how the key service took the start")?;
        if code != 0 {
            bail!("{} (blob {}, name {}, call {})", fault(code), key_blob.len(), app_id.len(), call.dump());
        }
        // The answer is the out-parameters, then the number of the
        // operation. Step over the parameters; the number is what is kept.
        answered_parameters(&mut read).context("read what the start answered with")?;
        read.u64().context("read the decryption the key service opened")
    }

    /// A key for the firmware running now, from one made under an older
    /// build.
    ///
    /// `upgradeKey` is called the way the phone's own storage code calls it,
    /// with the parameters a decryption is opened with; and the note the
    /// secure world wrote for the screen lock is handed over, since a key
    /// guarded by that lock will not be renewed without it. A key that is
    /// not guarded takes an empty note.
    fn upgrade(&self, key_blob: &[u8], app_id: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.bytes(key_blob);
        Self::upgrade_params(&mut call, app_id);
        vouched(&mut call, note);
        let reply = self.device.transact(UPGRADE_KEY, &call).context("renew the key")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("renew the key")?;
        let code = read.i32().context("read how the key service took the renewal")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        Ok(read.blob().context("read the renewed key")?.to_vec())
    }

    fn update(&self, operation: u64, input: &[u8]) -> Result<Vec<u8>> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.u64(operation);
        parameters(&mut call, &[]);
        call.bytes(input);
        vouched(&mut call, None);
        verified(&mut call);
        let reply = self.device.transact(UPDATE, &call).context("feed the decryption")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("feed the decryption")?;
        let code = read.i32().context("read how the decryption took the input")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        // The input consumed, the out-parameters, then the output.
        read.i32().context("read how much input was taken")?;
        answered_parameters(&mut read).context("read what the decryption answered with")?;
        Ok(read.blob().context("read what the decryption gave back")?.to_vec())
    }

    fn finish(&self, operation: u64) -> Result<Vec<u8>> {
        let mut call = Message::call(HARDWARE_SERVICE);
        call.u64(operation);
        parameters(&mut call, &[]);
        call.bytes(&[]);
        call.bytes(&[]);
        vouched(&mut call, None);
        verified(&mut call);
        let reply = self.device.transact(FINISH, &call).context("close the decryption")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("close the decryption")?;
        let code = read.i32().context("read how the decryption ended")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        answered_parameters(&mut read).context("read what the end answered with")?;
        Ok(read.blob().context("read what the decryption ended with")?.to_vec())
    }

    /// Whether the secure world will unwrap the key at all: a decryption is
    /// opened on it under a nonce of nothing and dropped again, which reads
    /// nothing and changes nothing.
    pub fn usable(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        let operation = self.open_any(key_blob, app_id, &[0; NONCE_BYTES], None)?;
        let mut call = Message::call(HARDWARE_SERVICE);
        call.u64(operation);
        let reply = self.device.transact(ABORT, &call).context("drop the decryption")?;
        let mut read = Answer::new(reply.bytes());
        read.status().context("drop the decryption")?;
        let code = read.i32().context("read how the decryption was dropped")?;
        if code != 0 {
            bail!("{}", fault(code));
        }
        Ok(())
    }
}

/// What the key service's error number means, in this program's words.
fn fault(code: i32) -> String {
    match code {
        KEY_REQUIRES_UPGRADE => "the key was made under an older build of the phone's firmware and has to be renewed".into(),
        other => format!("the key service refused the call with its error {other}"),
    }
}

/// The key service's own number for why it refused, where the failure came
/// from the service rather than from this program.
fn refused_with(e: &anyhow::Error) -> Option<i32> {
    for cause in e.chain() {
        let said = cause.to_string();
        if let Some(rest) = said.strip_prefix("the key service refused the call with its error ") {
            if let Ok(code) = rest.trim().parse::<i32>() {
                return Some(code);
            }
        }
        if said.contains("has to be renewed") {
            return Some(KEY_REQUIRES_UPGRADE);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[(i32, Value<'_>)]) -> Vec<i32> {
        list.iter().map(|(tag, _)| *tag).collect()
    }

    #[test]
    fn a_decryption_names_its_binding_and_nonce_and_no_purpose() {
        let list = gcm_param_list(b"bound", &[7; 12]);
        assert_eq!(tags(&list), [TAG_BLOCK_MODE, TAG_MAC_LENGTH, TAG_PADDING, TAG_APPLICATION_ID, TAG_NONCE]);
        assert!(!tags(&list).contains(&TAG_PURPOSE), "the purpose is the call's first value");
    }

    #[test]
    fn a_renewal_names_its_binding_and_no_crypto_parameter() {
        assert!(renewal_param_list(&[]).is_empty(), "an unbound key has nothing to name");
        assert_eq!(tags(&renewal_param_list(b"bound")), [TAG_APPLICATION_ID]);
        for list in [renewal_param_list(&[]), renewal_param_list(b"bound")] {
            let list = tags(&list);
            assert!(!list.contains(&TAG_NONCE), "a renewal with a nonce is refused");
            assert!(!list.contains(&TAG_BLOCK_MODE) && !list.contains(&TAG_MAC_LENGTH) && !list.contains(&TAG_PADDING), "the QTI keymaster 4.0 HAL refuses a renewal with the decryption's crypto parameters (-38)");
            assert!(!list.contains(&TAG_PURPOSE));
        }
    }

    #[test]
    fn a_refusal_is_read_back_by_its_number() {
        let refused = anyhow::anyhow!("the key service refused the call with its error -26");
        assert_eq!(refused_with(&refused), Some(-26));
        let renewed = anyhow::anyhow!("the key has to be renewed");
        assert_eq!(refused_with(&renewed), Some(KEY_REQUIRES_UPGRADE));
        assert_eq!(refused_with(&anyhow::anyhow!("something else")), None);
    }
}
