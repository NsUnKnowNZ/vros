/* Extra link rules for VROS user programs, on top of lld's default layout.
 * `.comment` holds the linker's version string, which names where that lld
 * was built and so differs between the Windows and Linux toolchains. */
SECTIONS {
    /DISCARD/ : { *(.comment) }
} INSERT AFTER .bss;
