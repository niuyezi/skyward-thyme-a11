//! Android boot images with header version 3 or 4, and the newc archives
//! their ramdisks are: read, changed and written again, by the image packer
//! on a computer and by the recovery on the phone.

mod image;
mod merge;
mod ramdisk;
mod refit;

pub use image::BootImage;
pub use merge::{merge, reads_ramdisk, Reads, Refused, Wants};
pub use ramdisk::{lz4_legacy, Compression, Entry, Ramdisk};
pub use refit::{donor_head, donor_ramdisk, refit, refit_into, refit_into_with_kernel, refit_kernel, refit_kernel_into};
