/*
 * Devices QEMU's own tables don't have, for the ACPI server's tests: a
 * battery (one _BIX in mWh, half charged, discharging), an AC adapter
 * that is offline, and a closed lid. The test suite compiles this with
 * iasl and adds it with -acpitable.
 *
 * Like many laptops' firmware, it reads a PCI device's configuration
 * through a SystemMemory region over the ECAM window while the table
 * loads: here the q35 host bridge's IDs (MCFG at 0xE0000000). The battery
 * is present only if that read gave the right answer.
 */
DefinitionBlock ("", "SSDT", 2, "KILN", "TESTDEVS", 0x00000001)
{
    OperationRegion (HBCF, SystemMemory, 0xE0000000, 0x04)  // 00:00.0, offset 0
    Field (HBCF, DWordAcc, NoLock, Preserve) { HBID, 32 }
    Name (HBOK, Zero)
    If (HBID == 0x29C08086) { HBOK = One }  // vendor 8086, device 29c0

    Scope (\_SB)
    {
        Device (BAT0)
        {
            Name (_HID, EisaId ("PNP0C0A"))
            Name (_UID, One)
            Method (_STA, 0, NotSerialized)
            {
                If (HBOK) { Return (0x1F) }
                Return (Zero)
            }
            // _BIX through a named package: this iasl's package check
            // disagrees with ACPI 6.5's revision-0 layout.
            Name (BIXP, Package (20)
            {
                Zero,           // revision 0 (ACPI 4.0)
                Zero,           // power unit: mWh
                52000,          // design capacity
                47300,          // last full charge capacity
                One,            // rechargeable
                11550,          // design voltage (mV)
                2365, 473,      // warning, low
                123,            // cycle count
                100000, 0, 0, 0, 0, 0, 0,
                "KILN-TEST-1",  // model
                "0",            // serial (not shown)
                "LiP",          // type
                "kiln"          // OEM
            })
            Method (_BIX, 0, NotSerialized) { Return (BIXP) }
            Method (_BST, 0, NotSerialized)
            {
                Return (Package (4) { One, 9100, 23650, 11900 })  // discharging at 9.1 W, 23.65 Wh left
            }
        }

        Device (ADP1)
        {
            Name (_HID, "ACPI0003")
            Method (_STA, 0, NotSerialized) { Return (0x0F) }
            Method (_PSR, 0, NotSerialized) { Return (Zero) }
        }

        Device (LID0)
        {
            Name (_HID, EisaId ("PNP0C0D"))
            Method (_STA, 0, NotSerialized) { Return (0x0F) }
            Method (_LID, 0, NotSerialized) { Return (Zero) }
        }
    }
}
