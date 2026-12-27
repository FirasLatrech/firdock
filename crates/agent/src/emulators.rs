// Programs for other processors. The kernel starts an emulator for them, which it picks by the first bytes of
// the file (binfmt_misc): Apple's Rosetta for x86-64 if the Mac has it, and QEMU for everything else.
use std::fs;
use std::path::Path;

const BINFMT: &str = "/proc/sys/fs/binfmt_misc";
pub const ROSETTA: &str = "/mnt/rosetta/rosetta";

/// Bits, whether the first byte of a number is its highest, and the processor's number in a file's header.
struct Kind(u8, bool, u16);

const X86_64: Kind = Kind(64, false, 62);
// The names of Alpine's packages, see image/Dockerfile. image/containerd.toml lists the same processors.
const QEMU: [(&str, Kind); 6] = [
    ("qemu-arm", Kind(32, false, 40)),
    ("qemu-i386", Kind(32, false, 3)),
    ("qemu-ppc64le", Kind(64, false, 21)),
    ("qemu-riscv64", Kind(64, false, 243)),
    ("qemu-s390x", Kind(64, true, 22)),
    ("qemu-x86_64", X86_64),
];
// F opens the emulator now, so that it's there in every container. With P a program sees the name it was called
// by, like `-sh` for a login shell, and with C sudo works. K and N are ours (image/kernel/patches/25): K keeps it
// when a Linux machine loads emulators of its own, and N passes it over where /proc is missing.
const FLAGS: &str = "POCFK";
const ROSETTA_FLAGS: &str = "POCFKN";

/// What the kernel wants to be told.
fn rule(name: &str, kind: &Kind, emulator: &str, flags: &str) -> String {
    let number = |n: u16| if kind.1 { n.to_be_bytes() } else { n.to_le_bytes() };
    let mut magic = [0; 20];
    let mut mask = [0; 20];
    magic[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', if kind.0 == 64 { 2 } else { 1 }, if kind.1 { 2 } else { 1 }, 1]);
    mask[..7].fill(0xff);
    // The next bytes say little, and AppImages have a mark of their own there.
    magic[16..18].copy_from_slice(&number(2));
    // Without its last bit: 2 is a program that has a fixed address, 3 one that doesn't.
    mask[16..18].copy_from_slice(&number(0xfffe));
    magic[18..].copy_from_slice(&number(kind.2));
    mask[18..].fill(0xff);
    let hex = |bytes: [u8; 20]| bytes.iter().map(|b| format!("\\x{b:02x}")).collect::<String>();
    format!(":{name}:M::{}:{}:{emulator}:{flags}", hex(magic), hex(mask))
}

/// Has to come before the first container starts.
pub fn register() {
    if !Path::new(BINFMT).join("register").exists() {
        let kind = c"binfmt_misc".as_ptr();
        unsafe { libc::mount(kind, c"/proc/sys/fs/binfmt_misc".as_ptr(), kind, 0, std::ptr::null()) };
    }
    let qemu = QEMU.iter().map(|(name, kind)| rule(name, kind, &format!("/usr/bin/{name}"), FLAGS));
    // The last one that fits is asked first.
    let rosetta = Path::new(ROSETTA).exists().then(|| rule("rosetta", &X86_64, ROSETTA, ROSETTA_FLAGS));
    for rule in qemu.chain(rosetta) {
        if let Err(e) = fs::write(format!("{BINFMT}/register"), &rule) {
            eprintln!("agent: programs for {} won't run: {e}", rule.split(':').nth(1).unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // As the kernel compares them (fs/binfmt_misc.c).
    fn matches(rule: &str, file: &[u8]) -> bool {
        let part = |n| rule.split(':').nth(n).unwrap();
        let bytes = |hex: &str| hex.split("\\x").skip(1).map(|b| u8::from_str_radix(b, 16).unwrap()).collect::<Vec<u8>>();
        let (magic, mask) = (bytes(part(4)), bytes(part(5)));
        magic.len() == 20 && mask.len() == 20 && (0..20).all(|i| (file[i] ^ magic[i]) & mask[i] == 0)
    }

    #[test]
    fn each_program_gets_its_own_emulator() {
        let taken = |file: &[u8]| QEMU.iter().filter(|(n, k)| matches(&rule(n, k, "/e", FLAGS), file)).map(|(n, _)| *n).collect::<Vec<_>>().join(" ");
        assert_eq!(taken(b"\x7fELF\x01\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\x28\0"), "qemu-arm");
        assert_eq!(taken(b"\x7fELF\x01\x01\x01\x03\0\0\0\0\0\0\0\0\x03\0\x03\0"), "qemu-i386");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x03\0\x15\0"), "qemu-ppc64le");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x03\0\xf3\0"), "qemu-riscv64");
        assert_eq!(taken(b"\x7fELF\x02\x02\x01\0\0\0\0\0\0\0\0\0\0\x03\0\x16"), "qemu-s390x");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\x3e\0"), "qemu-x86_64");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0"), "qemu-x86_64", "an AppImage");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\xb7\0"), "", "our own processor's");
        assert_eq!(taken(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x01\0\x3e\0"), "", "a part of a program");
    }

    #[test]
    fn rules_say_what_the_kernel_expects() {
        let r = rule("qemu-s390x", &QEMU[4].1, "/usr/bin/qemu-s390x", FLAGS);
        assert_eq!(r, ":qemu-s390x:M::\\x7f\\x45\\x4c\\x46\\x02\\x02\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x02\\x00\\x16:\
            \\xff\\xff\\xff\\xff\\xff\\xff\\xff\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\xff\\xfe\\xff\\xff:/usr/bin/qemu-s390x:POCFK");
    }
}
