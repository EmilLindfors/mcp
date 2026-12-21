/* RP2040-like layout (boot2 region skipped). Only deltas matter. */
MEMORY {
  FLASH : ORIGIN = 0x10000100, LENGTH = 2048K - 0x100
  RAM   : ORIGIN = 0x20000000, LENGTH = 256K
}
