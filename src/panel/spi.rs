//! rppal SPI/GPIO backend (T3.1, spec §5: spidev + gpio-cdev, no C
//! bindings). Linux-only — compiled out elsewhere so the host (windows)
//! and CI x86 lanes build without the dep. DRIVERS LANE owns this file.
