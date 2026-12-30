use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RES_HEADER_SIZE: u32 = 32;
const RES_MEMORY_FLAGS: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE
const LANG_EN_US: u16 = 0x0409;

fn u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn write_res_entry(out: &mut Vec<u8>, res_type: u16, res_id: u16, flags: u16, lang: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&RES_HEADER_SIZE.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&lang.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn compile_ico_to_res(ico: &[u8]) -> Vec<u8> {
    assert!(ico.len() >= 6, "voxis.ico truncated header");
    let reserved = u16_le(ico, 0);
    let ico_type = u16_le(ico, 2);
    let count = u16_le(ico, 4) as usize;
    assert!(reserved == 0 && ico_type == 1 && count >= 1, "invalid ICO header");
    assert!(ico.len() >= 6 + count * 16, "voxis.ico truncated directory");

    let mut res = Vec::with_capacity(ico.len() + 256);
    // Required 32-byte empty resource header at offset 0 of every .res file.
    write_res_entry(&mut res, 0, 0, 0, 0, &[]);

    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICON)
    group.extend_from_slice(&(count as u16).to_le_bytes()); // idCount

    for i in 0..count {
        let dir = 6 + i * 16;
        let width = ico[dir];
        let height = ico[dir + 1];
        let color_count = ico[dir + 2];
        let entry_reserved = ico[dir + 3];
        let planes = u16_le(ico, dir + 4);
        let bit_count = u16_le(ico, dir + 6);
        let bytes_in_res = u32_le(ico, dir + 8);
        let image_offset = u32_le(ico, dir + 12) as usize;
        let end = image_offset
            .checked_add(bytes_in_res as usize)
            .expect("ICO offset overflow");
        assert!(end <= ico.len(), "ICO image slice out of bounds");

        let icon_id = (i + 1) as u16;
        write_res_entry(
            &mut res,
            RT_ICON,
            icon_id,
            RES_MEMORY_FLAGS,
            LANG_EN_US,
            &ico[image_offset..end],
        );

        group.push(width);
        group.push(height);
        group.push(color_count);
        group.push(entry_reserved);
        group.extend_from_slice(&(if planes == 0 { 1 } else { planes }).to_le_bytes());
        group.extend_from_slice(&bit_count.to_le_bytes());
        group.extend_from_slice(&bytes_in_res.to_le_bytes());
        group.extend_from_slice(&icon_id.to_le_bytes());
    }

    write_res_entry(&mut res, RT_GROUP_ICON, 1, RES_MEMORY_FLAGS, LANG_EN_US, &group);
    res
}

fn main() {
    println!("cargo:rerun-if-changed=assets/voxis.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets").join("voxis.ico");
    let ico = fs::read(&ico_path).expect("failed to read assets/voxis.ico");
    let res = compile_ico_to_res(&ico);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("voxis.res");
    fs::write(&res_path, res).expect("failed to write voxis.res");

    println!("cargo:rustc-link-arg={}", res_path.display());
}
