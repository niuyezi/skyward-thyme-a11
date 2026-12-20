#!/usr/bin/env python3
"""Generate the KernelPatch branch packages the recovery carries.

Each package is a zip whose update-binary script unpacks the boot
partition's kernel, embeds a kernel patch image into it with kptools and
writes the image back. The script is written here, with the LF endings
shell scripts need, because a text editor on Windows would write CRLF.
"""

import zipfile
from pathlib import Path

RES = Path(__file__).resolve().parent
SCRIPT_PATH = "META-INF/com/google/android/update-binary"

SCRIPT = r"""#!/system/bin/sh
# KernelPatch boot patching for Skyward: unpack the boot partition's
# kernel, embed a kernel patch image into it with kptools, and write the
# image back. The install engine runs this as it runs any update-binary:
# $1 the recovery API version, $2 the fd to answer on, $3 the package.
OUTFD=$2
TOOLS=/skyward/kpatch
WORK=/tmp/kpatch
KPIMG=__KPIMG__
KEYARGS=__KEYARGS__

ui_print() {
    echo "ui_print $1" > /proc/self/fd/$OUTFD
    echo "ui_print" > /proc/self/fd/$OUTFD
}

ui_print "- Skyward KernelPatch patching"
rm -rf $WORK
mkdir -p $WORK || { ui_print "! cannot make a work folder"; exit 1; }
cp $TOOLS/kptools $WORK/kptools || { ui_print "! cannot copy kptools"; exit 1; }
chmod 755 $WORK/kptools

# The boot partition of the slot this recovery runs from.
SLOT=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^androidboot\.slot_suffix=//p')
BOOT=/dev/block/by-name/boot$SLOT
[ -b "$BOOT" ] || BOOT=/dev/block/by-name/boot
[ -b "$BOOT" ] || { ui_print "! no boot partition found"; exit 1; }
ui_print "- boot partition: $BOOT"

dd if=$BOOT of=$WORK/boot.img bs=1048576 || { ui_print "! cannot read the boot image"; exit 1; }
cd $WORK || exit 1
./kptools unpack boot.img || { ui_print "! cannot unpack the boot image"; exit 1; }
[ -f kernel ] || { ui_print "! the boot image holds no kernel"; exit 1; }
# The partition's own copy is read again by the rebuild below; this one only
# took up room, and the folder it is in is the recovery's memory.
rm -f boot.img

# KernelPatch reads the kernel's symbols through kallsyms; a kernel
# without it is one nothing here can patch, and the phone keeps the boot
# image it had.
FLAGS=$(./kptools -i kernel -f 2>&1)
case "$FLAGS" in
    *CONFIG_KALLSYMS=y*) ;;
    *) ui_print "! the kernel has no CONFIG_KALLSYMS=y"; ui_print "! KernelPatch cannot patch this kernel"; exit 1 ;;
esac
case "$FLAGS" in
    *CONFIG_KALLSYMS_ALL=y*) ui_print "- kernel compatibility: full" ;;
    *) ui_print "- kernel compatibility: basic, no KALLSYMS_ALL" ;;
esac

# A boot image patched already is refused: patching one again stacks
# kernel patch images, and no manager can tell which is whose.
STATE=$(./kptools -i kernel -l 2>&1)
case "$STATE" in
    *patched=true*) ui_print "! this boot image is patched already"; exit 1 ;;
esac

mv kernel kernel_original || exit 1
./kptools -p -i kernel_original $KEYARGS -k $KPIMG -o kernel || { ui_print "! patching the kernel failed"; exit 1; }
VERIFY=$(./kptools -i kernel -l 2>&1)
case "$VERIFY" in
    *patched=true*) ;;
    *) ui_print "! the patched kernel does not verify"; exit 1 ;;
esac

# Rebuild through the recovery itself: kptools repack writes a bare boot
# image, dropping the AVB footer and the image the bootloader checks. The
# recovery keeps the donor's ramdisk and header, puts the patched kernel
# in place, and writes the vbmeta image and footer afresh.
if ! ERR=$(/system/bin/recovery kpatch "$BOOT" kernel new-boot.img 2>&1); then
  ui_print "! cannot rebuild the boot image"
  ui_print "  $(printf '%s' "$ERR" | tr '\n' ' ')"
  exit 1
fi
[ -f new-boot.img ] || { ui_print "! no boot image came out of the rebuild"; exit 1; }
[ "$(head -c 8 new-boot.img)" = "ANDROID!" ] || { ui_print "! the rebuilt image is not a boot image"; exit 1; }

dd if=new-boot.img of=$BOOT bs=1048576 conv=fsync || { ui_print "! writing the boot partition failed"; exit 1; }
sync
rm -rf $WORK
ui_print "- patched. Install this branch's manager in the system."
# A manager's complete uninstall puts back the boot image it saved before it
# patched the kernel, and on a phone whose recovery lives in that image's
# ramdisk it takes the recovery with it. Say so here, where the branch was
# just chosen, and name the way out that keeps it.
ui_print "- to remove this patch later, run 'recovery unpatch' in the terminal:"
ui_print "  a manager's complete uninstall writes back an old boot image, and"
ui_print "  the recovery kept in its ramdisk goes with it."
exit 0
"""

# Every branch is given the same superkey, so one key answers for whichever
# manager is installed. Left out, kptools embeds an all-zero root superkey:
# the patch itself still loads and hooks the system call table, but a manager
# cannot authenticate against it, so it reports the kernel as not patched and
# brings up no daemon. The recovery cannot ask for a key the way a manager's
# own installer does, so it is fixed here.
BRANCHES = [
    ("APatch", "akpimg", "-S su"),
    ("FolkPatch", "fkpimg", "-S su"),
    ("Aster", "askpimg", "-S su"),
]

for name, kpimg, key in BRANCHES:
    script = SCRIPT.replace("__KPIMG__", f"$TOOLS/{kpimg}").replace("__KEYARGS__", key)
    out = RES / f"{name}.zip"
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr(SCRIPT_PATH, script)
    print(f"{out.name}: {out.stat().st_size} bytes")
