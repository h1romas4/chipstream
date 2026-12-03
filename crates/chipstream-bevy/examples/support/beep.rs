use chipstream_bevy::Ym2151Spec;

/// A short four-operator sound on channel zero.
pub fn beep(key_code: u8) -> Vec<(u32, Ym2151Spec)> {
    let mut writes = Vec::new();
    let mut write = |offset, register, value| writes.push((offset, Ym2151Spec { register, value }));
    write(0, 0x08, 0x00);
    write(0, 0x20, 0xc7);
    write(0, 0x28, key_code);
    write(0, 0x30, 0x00);
    for operator in [0x00, 0x08, 0x10, 0x18] {
        write(0, 0x40 + operator, 0x01);
        write(0, 0x60 + operator, 0x18);
        write(0, 0x80 + operator, 0x1f);
        write(0, 0xa0 + operator, 0x00);
        write(0, 0xc0 + operator, 0x00);
        write(0, 0xe0 + operator, 0x0f);
    }
    write(0, 0x08, 0x78);
    write(4_800, 0x08, 0x00);
    writes
}
