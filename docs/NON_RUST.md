# Non-Rust components

Ledger of every non-Rust component that runs as part of a VROS system, and why.
Adding an entry needs Andre's approval first (working rules).

Tools that only run on the development host or in CI (QEMU, git, the Rust
toolchain's LLVM) are not part of VROS and are listed in `DEV_SETUP.md` instead.

| Component | Runs where | Why it is needed | Since | Approved |
|---|---|---|---|---|
| OVMF (EDK II UEFI firmware, C) | Inside the QEMU virtual machine, before `vros-boot` | It is the virtual machine's firmware: the equivalent of the vendor UEFI on real hardware, which loads `BOOTX64.EFI`. VROS hands over at `ExitBootServices` and calls no firmware code afterwards. | M1 | Covered by the brief's firmware exception; listed for visibility |

Notes:

- QEMU's PCI option ROMs: the test and run configurations attach no network
  card, so no iPXE ROM is loaded. The standard VGA device's legacy video BIOS
  ROM is present on the bus but OVMF does not execute legacy option ROMs.
- Real hardware will add vendor firmware here (e.g. CPU microcode, GPU display
  firmware) as each real-hardware milestone needs it.
