//! Rebuilding the boot image a start from memory leaves behind, from the
//! phone's own image of that partition and this recovery's ramdisk: the
//! phone's kernel and the header it wrote are kept, only the ramdisk is
//! replaced, and the image is footed again as `skyward-pack` feet one. The
//! result is what a flash of the recovery's own image from a computer would
//! leave, made from inside instead.

use crate::BootImage;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

/// The unit an image and its vbmeta image are laid out in, and the footer's
/// own length and the vbmeta image's header, as `skyward-pack` lays them.
const BLOCK: usize = 4096;
const FOOTER_LEN: usize = 64;
const HEADER_LEN: usize = 256;
const TAG_HASH: u64 = 2;
const RELEASE: &[u8] = b"skyward-pack";

/// The boot image `donor` holds with its ramdisk replaced by `ramdisk`, the
/// recovery's own, kept compressed as `donor`'s ramdisk already was: the
/// phone's kernel, its command line and every other header field stay, so a
/// normal start goes to the system and the key that asks for the recovery
/// still reaches it. `partition` and `partition_size` name the partition the
/// image goes back into, and its vbmeta image and footer are made afresh.
pub fn refit(donor: &[u8], ramdisk: Vec<u8>, partition: &str, partition_size: usize) -> Result<Vec<u8>> {
    ensure!(donor.starts_with(b"ANDROID!"), "the image the phone's boot partition holds is not a boot image");
    let mut image = BootImage::parse(donor).context("read the phone's boot image")?;
    image.ramdisk = ramdisk;
    let bytes = image.to_bytes()?;
    let digest = Sha256::digest(&bytes);
    footed(&bytes, partition, partition_size, &digest)
}

/// `image` grown to fill a `partition_size`-byte partition named
/// `partition`: the image, its vbmeta image from the next block on, and the
/// footer locating that in the partition's last bytes, zeros between.
fn footed(image: &[u8], partition: &str, partition_size: usize, salt: &[u8]) -> Result<Vec<u8>> {
    let digest = Sha256::new().chain_update(salt).chain_update(image).finalize();
    let vbmeta = vbmeta(&hash_descriptor(image.len() as u64, partition, salt, &digest));
    let offset = image.len().next_multiple_of(BLOCK);
    let end = offset + vbmeta.len().next_multiple_of(BLOCK);
    ensure!(
        end + BLOCK <= partition_size,
        "a {}-byte image and its vbmeta image do not fit a {partition_size}-byte {partition} partition beside its footer",
        image.len()
    );
    let size = partition_size;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(image);
    out.resize(offset, 0);
    out.extend_from_slice(&vbmeta);
    out.resize(size - FOOTER_LEN, 0);
    out.extend_from_slice(b"AVBf");
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    for n in [image.len(), offset, vbmeta.len()] {
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.resize(size, 0);
    Ok(out)
}

/// A descriptor saying the first `image_size` bytes of `partition`, salted
/// with `salt`, hash to `digest` under SHA-256.
fn hash_descriptor(image_size: u64, partition: &str, salt: &[u8], digest: &[u8]) -> Vec<u8> {
    let mut algorithm = [0u8; 32];
    algorithm[..6].copy_from_slice(b"sha256");
    let mut d = Vec::new();
    d.extend_from_slice(&TAG_HASH.to_be_bytes());
    d.extend_from_slice(&0u64.to_be_bytes());
    d.extend_from_slice(&image_size.to_be_bytes());
    d.extend_from_slice(&algorithm);
    for n in [partition.len(), salt.len(), digest.len(), 0] {
        d.extend_from_slice(&(n as u32).to_be_bytes());
    }
    d.extend_from_slice(&[0; 60]);
    d.extend_from_slice(partition.as_bytes());
    d.extend_from_slice(salt);
    d.extend_from_slice(digest);
    d.resize(d.len().next_multiple_of(8), 0);
    let following = (d.len() - 16) as u64;
    d[8..16].copy_from_slice(&following.to_be_bytes());
    d
}

/// An unsigned vbmeta image holding `descriptors`: its header, an empty
/// authentication block and the descriptors as its auxiliary block.
fn vbmeta(descriptors: &[u8]) -> Vec<u8> {
    let aux = descriptors.len().next_multiple_of(64);
    let mut v = Vec::with_capacity(HEADER_LEN + aux);
    v.extend_from_slice(b"AVB0");
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&0u64.to_be_bytes());
    v.extend_from_slice(&(aux as u64).to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    let n = descriptors.len();
    for field in [0, 0, 0, 0, n, 0, n, 0, 0, n, 0] {
        v.extend_from_slice(&(field as u64).to_be_bytes());
    }
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(RELEASE);
    v.resize(HEADER_LEN, 0);
    v.extend_from_slice(descriptors);
    v.resize(HEADER_LEN + aux, 0);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use abootimg_oxide::{Header, HeaderV3, OsVersionPatch};

    /// A boot image with a kernel and `ramdisk`, padded to a page.
    fn boot(kernel: &[u8], ramdisk: &[u8]) -> Vec<u8> {
        let header = HeaderV3 {
            kernel_size: kernel.len() as u32,
            ramdisk_size: ramdisk.len() as u32,
            osversionpatch: OsVersionPatch(0),
            cmdline: Box::new([0; 1536]),
            v4_signature_size: Some(0),
        };
        let mut out = Vec::new();
        Header::V3(header).write(&mut out).unwrap();
        out.resize(4096, 0);
        out.resize(4096 + kernel.len().div_ceil(4096) * 4096, 0x4b);
        out.extend_from_slice(ramdisk);
        out.resize(out.len().div_ceil(4096) * 4096, 0);
        out
    }

    #[test]
    fn a_refit_image_keeps_the_donor_kernel_and_takes_the_new_ramdisk() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let out = refit(&donor, vec![b'N'; 4096], "boot", 192 * 1024 * 1024).unwrap();
        let image = BootImage::parse(&out).unwrap();
        assert_eq!(image.kernel, vec![b'K'; 8192], "the donor's kernel is kept");
        assert_eq!(image.ramdisk, vec![b'N'; 4096], "the recovery's ramdisk is in");
        assert_eq!(out.len(), 192 * 1024 * 1024, "the image fills its partition");
        assert_eq!(&out[out.len() - 64..out.len() - 60], b"AVBf", "a footer ends it");
    }

    #[test]
    fn an_image_that_is_not_a_boot_image_is_refused() {
        assert!(refit(b"not a boot image", vec![0; 4096], "boot", 1024 * 1024).is_err());
    }

    #[test]
    fn an_image_too_large_for_its_partition_is_refused() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        assert!(refit(&donor, vec![b'N'; 8192], "boot", 16384).is_err());
    }
}
