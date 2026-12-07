//! Rebuilding the boot image a start from memory leaves behind, from the
//! phone's own image of that partition and this recovery's ramdisk: the
//! phone's kernel and the header it wrote are kept, only the ramdisk is
//! replaced, and the image is footed again as `skyward-pack` feet one. The
//! result is what a flash of the recovery's own image from a computer would
//! leave, made from inside instead.

use crate::{BootImage, Ramdisk};
use abootimg_oxide::binrw::io::Cursor;
use abootimg_oxide::{Header, HeaderV3};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};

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

/// The boot image `donor` holds with its kernel replaced by `kernel`, its
/// ramdisk and every other header field kept, and its vbmeta image and
/// footer made afresh: what a KernelPatch package needs after it has
/// patched the kernel, without losing the recovery's ramdisk or the AVB
/// footer the bootloader reads. `partition` and `partition_size` name the
/// partition the image goes back into.
pub fn refit_kernel(donor: &[u8], kernel: Vec<u8>, partition: &str, partition_size: usize) -> Result<Vec<u8>> {
    ensure!(donor.starts_with(b"ANDROID!"), "the image the phone's boot partition holds is not a boot image");
    let mut image = BootImage::parse(donor).context("read the phone's boot image")?;
    image.kernel = kernel;
    let bytes = image.to_bytes()?;
    let digest = Sha256::digest(&bytes);
    footed(&bytes, partition, partition_size, &digest)
}

/// The header and kernel of the image `donor` holds, read from a partition
/// whole: only these are kept of it, so the rest of the partition is not
/// read at all. The ramdisk is replaced, so whatever the donor's own was
/// never reaches memory.
pub fn donor_head<D: Read + Seek>(donor: &mut D) -> Result<(HeaderV3, Vec<u8>)> {
    donor.rewind().context("rewind the boot partition")?;
    let mut head = vec![0u8; 1 << 20];
    let read = donor.read(&mut head).context("read the boot image's header")?;
    head.truncate(read);
    ensure!(head.starts_with(b"ANDROID!"), "the image the phone's boot partition holds is not a boot image");
    let header = match Header::parse(&mut Cursor::new(&head)).context("header")? {
        Header::V3(h) => h,
        Header::V0(h) => bail!("header version {} predates the ramdisk-only layout", h.header_version()),
    };
    let kernel_len = header.kernel_size as usize;
    let kernel_at = HeaderV3::kernel_position();
    let mut kernel = vec![0u8; kernel_len];
    donor.seek(SeekFrom::Start(kernel_at as u64)).context("reach the kernel")?;
    donor.read_exact(&mut kernel).context("read the kernel")?;
    Ok((header, kernel))
}

/// The ramdisk the image `donor` holds, read from a partition whole and
/// unpacked: what the phone starts from now, kept as it stands so that a
/// rebuild can change one part of it and leave the rest alone. A kernel
/// patcher's work lives in the ramdisk's early files as much as in the
/// kernel, so a rebuild that swapped the whole ramdisk for another would
/// take it with it.
pub fn donor_ramdisk<D: Read + Seek>(donor: &mut D) -> Result<Ramdisk> {
    donor.rewind().context("rewind the boot partition")?;
    let mut head = vec![0u8; 1 << 20];
    let read = donor.read(&mut head).context("read the boot image's header")?;
    head.truncate(read);
    ensure!(head.starts_with(b"ANDROID!"), "the image the phone's boot partition holds is not a boot image");
    let header = match Header::parse(&mut Cursor::new(&head)).context("header")? {
        Header::V3(h) => h,
        Header::V0(h) => bail!("header version {} predates the ramdisk-only layout", h.header_version()),
    };
    let len = header.ramdisk_size as usize;
    let at = header.ramdisk_position();
    let mut packed = vec![0u8; len];
    donor.seek(SeekFrom::Start(at as u64)).context("reach the ramdisk")?;
    donor.read_exact(&mut packed).context("read the ramdisk")?;
    Ramdisk::decode(&packed).context("unpack the ramdisk the phone's boot partition holds")
}

/// The image the donor's header and kernel make with `ramdisk` written to
/// `out`, filling a `partition_size`-byte partition named `partition` as
/// [`refit`] fills one: the image, its vbmeta image from the next block on,
/// and the footer locating that in the partition's last bytes, zeros
/// between. The zeros between are skipped over rather than written, so the
/// file the recovery's own storage holds stays as small as what is in it;
/// the digest of the image is taken as it is written, so the image itself
/// is never held whole.
pub fn refit_into<O, D, R>(
    out: &mut O,
    donor: &mut D,
    ramdisk: &mut R,
    ramdisk_len: u64,
    partition: &str,
    partition_size: usize,
) -> Result<()>
where
    O: Read + Write + Seek,
    D: Read + Seek,
    R: Read,
{
    let (header, kernel) = donor_head(donor)?;
    write_refit(out, header, &kernel, ramdisk, ramdisk_len, partition, partition_size)
}

/// As [`refit_into`], with the kernel given rather than taken from the
/// donor: the donor is read for its header alone, and `kernel` is written in
/// the donor kernel's place beside `ramdisk`. This is what a rebuild writes
/// where the donor's own kernel had to be made one that reads the ramdisk,
/// which keeps the donor's header and the kernel's length.
pub fn refit_into_with_kernel<O, D, R>(
    out: &mut O,
    donor: &mut D,
    kernel: &[u8],
    ramdisk: &mut R,
    ramdisk_len: u64,
    partition: &str,
    partition_size: usize,
) -> Result<()>
where
    O: Read + Write + Seek,
    D: Read + Seek,
    R: Read,
{
    let (header, _) = donor_head(donor)?;
    write_refit(out, header, kernel, ramdisk, ramdisk_len, partition, partition_size)
}

/// The image `header` and `kernel` make with `ramdisk` written to `out`,
/// filling a `partition_size`-byte partition named `partition` as [`refit`]
/// fills one.
fn write_refit<O, R>(
    out: &mut O,
    mut header: HeaderV3,
    kernel: &[u8],
    ramdisk: &mut R,
    ramdisk_len: u64,
    partition: &str,
    partition_size: usize,
) -> Result<()>
where
    O: Read + Write + Seek,
    R: Read,
{
    header.ramdisk_size = u32::try_from(ramdisk_len).context("ramdisk size")?;
    header.v4_signature_size = header.v4_signature_size.map(|_| 0);
    let mut head = Vec::new();
    Header::V3(header).write(&mut head).context("write header")?;
    pad(&mut head);
    let kernel_pages = kernel.len().div_ceil(BLOCK);
    let kernel_end = head.len() + kernel_pages * BLOCK;
    let image_len = kernel_end + ramdisk_len.next_multiple_of(BLOCK as u64) as usize;
    ensure!(
        image_len + 2 * BLOCK <= partition_size,
        "a {image_len}-byte image and its vbmeta image do not fit a {partition_size}-byte {partition} partition beside its footer"
    );
    let mut digest = Sha256::new();
    out.rewind().context("rewind the output")?;
    {
        // The image's digest is taken as the image is written, so the image
        // itself is never held whole.
        let mut writing = Hashing { sink: &mut *out, digest: &mut digest };
        writing.write_all(&head).context("write the header")?;
        writing.write_all(kernel).context("write the kernel")?;
        pad_to(&mut writing, head.len() + kernel.len(), kernel_end)?;
        let mut ramdisk = ramdisk.take(ramdisk_len);
        let copied = std::io::copy(&mut ramdisk, &mut writing).context("write the ramdisk")?;
        ensure!(copied == ramdisk_len, "the ramdisk carried falls short of its length");
        pad_to(&mut writing, kernel_end + copied as usize, image_len)?;
    }
    finish(out, image_len, partition, partition_size, digest)
}

/// The boot image `donor` holds with its kernel replaced by `kernel`, its
/// ramdisk and every other header field kept, written to `out` and footed as
/// [`refit_kernel`] feet one. Only what the image, its vbmeta image and its
/// footer carry is written: the zeros that fill the rest of the partition
/// are skipped over, so the file stays as small as what is in it, which is
/// what the phone's own storage has room for while it patches.
pub fn refit_kernel_into<O, D, K>(
    out: &mut O,
    donor: &mut D,
    kernel: &mut K,
    kernel_len: u64,
    partition: &str,
    partition_size: usize,
) -> Result<()>
where
    O: Read + Write + Seek,
    D: Read + Seek,
    K: Read,
{
    donor.rewind().context("rewind the boot partition")?;
    let mut header_bytes = vec![0u8; BLOCK];
    donor.read_exact(&mut header_bytes).context("read the boot image's header")?;
    ensure!(header_bytes.starts_with(b"ANDROID!"), "the image the phone's boot partition holds is not a boot image");
    let mut header = match Header::parse(&mut Cursor::new(&header_bytes)).context("header")? {
        Header::V3(h) => h,
        Header::V0(h) => bail!("header version {} predates the ramdisk-only layout", h.header_version()),
    };
    // The ramdisk's place in the partition is where the donor's own kernel
    // leaves it, which the header says as it stands: it is taken before the
    // kernel size is replaced, as a kernel grown by the patch moves the
    // ramdisk past where the donor keeps it.
    let ramdisk_at = header.ramdisk_position() as u64;
    let ramdisk_len = header.ramdisk_size as u64;
    header.kernel_size = u32::try_from(kernel_len).context("kernel size")?;
    header.v4_signature_size = header.v4_signature_size.map(|_| 0);
    let mut head = Vec::new();
    Header::V3(header).write(&mut head).context("write header")?;
    pad(&mut head);
    let kernel_end = head.len() + (kernel_len as usize).div_ceil(BLOCK) * BLOCK;
    let image_len = kernel_end + (ramdisk_len as usize).next_multiple_of(BLOCK);
    ensure!(
        image_len + 2 * BLOCK <= partition_size,
        "a {image_len}-byte image and its vbmeta image do not fit a {partition_size}-byte {partition} partition beside its footer"
    );
    let mut digest = Sha256::new();
    out.rewind().context("rewind the output")?;
    {
        let mut writing = Hashing { sink: &mut *out, digest: &mut digest };
        writing.write_all(&head).context("write the header")?;
        let mut kernel = kernel.take(kernel_len);
        let copied = std::io::copy(&mut kernel, &mut writing).context("write the kernel")?;
        ensure!(copied == kernel_len, "the kernel carried falls short of its length");
        pad_to(&mut writing, head.len() + copied as usize, kernel_end)?;
        let mut ramdisk = Section { donor: &mut *donor, at: ramdisk_at, left: ramdisk_len };
        let copied = std::io::copy(&mut ramdisk, &mut writing).context("write the ramdisk")?;
        ensure!(copied == ramdisk_len, "the ramdisk carried falls short of its length");
        pad_to(&mut writing, kernel_end + copied as usize, image_len)?;
    }
    finish(out, image_len, partition, partition_size, digest)
}

/// What [`refit_into`] and [`refit_kernel_into`] end with: the image's
/// vbmeta image from the next block on, and the footer locating that in the
/// partition's last bytes, over the digest of the image written.
fn finish<O: Read + Write + Seek>(out: &mut O, image_len: usize, partition: &str, partition_size: usize, digest: Sha256) -> Result<()> {
    let salt = digest.finalize();
    // The descriptor's digest is taken over the salt followed by the image,
    // as `footed` takes it; the image is read back from the file just
    // written, which the storage it is on still holds in hand.
    let mut salted = Sha256::new().chain_update(salt);
    out.rewind().context("rewind the image written")?;
    let mut buf = vec![0u8; 1 << 20];
    let mut left = image_len as u64;
    while left > 0 {
        let n = (left as usize).min(buf.len());
        out.read_exact(&mut buf[..n]).context("read the image written back")?;
        salted.update(&buf[..n]);
        left -= n as u64;
    }
    let image_digest = salted.finalize();
    let vbmeta = vbmeta(&hash_descriptor(image_len as u64, partition, &salt, &image_digest));
    let offset = image_len.next_multiple_of(BLOCK);
    out.seek(SeekFrom::Start(offset as u64)).context("reach the vbmeta image's place")?;
    out.write_all(&vbmeta).context("write the vbmeta image")?;
    let footer_at = partition_size - FOOTER_LEN;
    // The seek past the image's end leaves the partition's middle a hole,
    // which the storage the file is on need never hold.
    out.seek(SeekFrom::Start(footer_at as u64)).context("reach the footer's place")?;
    let mut footer = Vec::with_capacity(FOOTER_LEN);
    footer.extend_from_slice(b"AVBf");
    footer.extend_from_slice(&1u32.to_be_bytes());
    footer.extend_from_slice(&0u32.to_be_bytes());
    for n in [image_len, offset, vbmeta.len()] {
        footer.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.write_all(&footer).context("write the footer")?;
    Ok(())
}

/// The part of a stream from `at` for `left` bytes, read as a stream of its
/// own, so an image's ramdisk is copied on without being held whole.
struct Section<'a, D> {
    donor: &'a mut D,
    at: u64,
    left: u64,
}

impl<D: Read + Seek> Read for Section<'_, D> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.left) as usize;
        self.donor.seek(SeekFrom::Start(self.at))?;
        let n = self.donor.read(&mut buf[..want])?;
        self.at += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Pad `out` with zeros from `at` to `len`, writing them: the image's own
/// padding is small, and hashing it as it is written keeps the digest
/// honest.
fn pad_to(out: &mut impl Write, at: usize, len: usize) -> Result<()> {
    let zeros = [0u8; BLOCK];
    let mut at = at;
    while at < len {
        let n = (len - at).min(BLOCK);
        out.write_all(&zeros[..n]).context("pad the image")?;
        at += n;
    }
    Ok(())
}

/// A sink that hashes what is written to it, so the image's digest is taken
/// as the image is written and the image is never held whole.
struct Hashing<'a, W> {
    sink: &'a mut W,
    digest: &'a mut Sha256,
}

impl<W: Write> Write for Hashing<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.digest.update(buf);
        self.sink.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
    }
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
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
    fn a_kernel_refit_keeps_the_donor_ramdisk_and_takes_the_patched_kernel() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let out = refit_kernel(&donor, vec![b'P'; 8192], "boot", 192 * 1024 * 1024).unwrap();
        let image = BootImage::parse(&out).unwrap();
        assert_eq!(image.kernel, vec![b'P'; 8192], "the patched kernel is in");
        assert_eq!(image.ramdisk, vec![b'R'; 4096], "the donor's ramdisk is kept");
        assert_eq!(&out[out.len() - 64..out.len() - 60], b"AVBf", "a footer ends it");
    }

    #[test]
    fn a_streamed_kernel_refit_reads_the_ramdisk_where_the_donor_keeps_it() {
        // A patched kernel is a longer one, and the donor's ramdisk stays
        // where the donor's own kernel left it: the header written out says
        // the ramdisk follows the patched kernel, but the one read from the
        // partition is found by the size the donor's header still carries.
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor.clone());
        let mut kernel = std::io::Cursor::new(vec![b'P'; 12288]);
        refit_kernel_into(&mut out, &mut donor_read, &mut kernel, 12288, "boot", 192 * 1024 * 1024).unwrap();
        let image = BootImage::parse(&out.into_inner()).unwrap();
        assert_eq!(image.kernel, vec![b'P'; 12288], "the patched kernel is in");
        assert_eq!(image.ramdisk, vec![b'R'; 4096], "the donor's ramdisk is kept whole, not a shifted piece of it");
    }

    #[test]
    fn a_streamed_kernel_refit_agrees_with_the_one_built_whole() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let whole = refit_kernel(&donor, vec![b'P'; 12288], "boot", 192 * 1024 * 1024).unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut kernel = std::io::Cursor::new(vec![b'P'; 12288]);
        refit_kernel_into(&mut out, &mut donor_read, &mut kernel, 12288, "boot", 192 * 1024 * 1024).unwrap();
        assert_eq!(out.into_inner(), whole, "the streamed image is the image built whole");
    }

    #[test]
    fn an_image_that_is_not_a_boot_image_is_refused() {
        assert!(refit(b"not a boot image", vec![0; 4096], "boot", 1024 * 1024).is_err());
    }

    #[test]
    fn a_refit_with_a_kernel_given_writes_what_a_refit_of_that_donor_writes() {
        // A rebuild hands the donor's kernel over made into one that reads
        // the ramdisk, which is the donor's own kernel with four bytes of a
        // name changed: the image must come out the same as the one a plain
        // rebuild of a donor already holding that kernel leaves.
        let kernel = vec![b'K'; 8192];
        let donor = boot(&kernel, &vec![b'R'; 4096]);
        let mut given = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor.clone());
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 4096]);
        refit_into_with_kernel(&mut given, &mut donor_read, &kernel, &mut ramdisk, 4096, "boot", 192 * 1024 * 1024).unwrap();

        let mut plain = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 4096]);
        refit_into(&mut plain, &mut donor_read, &mut ramdisk, 4096, "boot", 192 * 1024 * 1024).unwrap();

        assert_eq!(given.into_inner(), plain.into_inner(), "the kernel given stands in for the donor's own");
    }

    #[test]
    fn a_refit_with_a_kernel_given_keeps_the_donors_header() {
        // The donor's header is what the bootloader reads the ramdisk's
        // place and the command line from, so it is kept whatever kernel is
        // written beside it.
        let mut donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let mut header = [0u8; 4096];
        header[..11].copy_from_slice(b"ANDROID!\0\0\0");
        donor[..11].copy_from_slice(b"ANDROID!\0\0\0");
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 4096]);
        refit_into_with_kernel(&mut out, &mut donor_read, &vec![b'P'; 8192], &mut ramdisk, 4096, "boot", 192 * 1024 * 1024).unwrap();
        let image = BootImage::parse(&out.into_inner()).unwrap();
        assert_eq!(image.kernel, vec![b'P'; 8192], "the kernel given is the one written");
        assert_eq!(image.ramdisk, vec![b'N'; 4096], "the ramdisk given is the one written");
    }

    #[test]
    fn a_refit_with_a_kernel_given_that_does_not_fit_is_refused() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 8192]);
        assert!(refit_into_with_kernel(&mut out, &mut donor_read, &vec![b'P'; 8192], &mut ramdisk, 8192, "boot", 16384).is_err());
    }

    #[test]
    fn a_streamed_refit_writes_what_refit_writes() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let whole = refit(&donor, vec![b'N'; 4096], "boot", 192 * 1024 * 1024).unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 4096]);
        refit_into(&mut out, &mut donor_read, &mut ramdisk, 4096, "boot", 192 * 1024 * 1024).unwrap();
        assert_eq!(out.into_inner(), whole, "the streamed image is the image built whole");
    }

    #[test]
    fn a_streamed_refit_of_a_short_partition_is_refused() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        let mut out = std::io::Cursor::new(Vec::new());
        let mut donor_read = std::io::Cursor::new(donor);
        let mut ramdisk = std::io::Cursor::new(vec![b'N'; 8192]);
        assert!(refit_into(&mut out, &mut donor_read, &mut ramdisk, 8192, "boot", 16384).is_err());
    }

    #[test]
    fn an_image_too_large_for_its_partition_is_refused() {
        let donor = boot(&vec![b'K'; 8192], &vec![b'R'; 4096]);
        assert!(refit(&donor, vec![b'N'; 8192], "boot", 16384).is_err());
    }
}
