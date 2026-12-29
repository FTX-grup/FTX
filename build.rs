//! Embed the FTX Windows Explorer icon without a resource compiler or build dependencies.
//! MSVC LINK accepts a Win32 .res file as a positional input and converts it via CVTRES.
use std::{env, fs, path::PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const GROUP_ICON_ID: u16 = 1;
const ICON_MEMORY_FLAGS: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE
const MAX_ICO_SIZE: usize = 32 * 1024 * 1024;
const MAX_IMAGES: usize = 256;

struct IconImage<'a> {
    directory: [u8; 12],
    bits: &'a [u8],
}

fn word(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset.checked_add(2).ok_or("ICO offset overflow")?;
    let field = bytes.get(offset..end).ok_or("Truncated ICO word")?;
    Ok(u16::from_le_bytes(
        field.try_into().map_err(|_| "Invalid ICO word")?,
    ))
}

fn dword(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset.checked_add(4).ok_or("ICO offset overflow")?;
    let field = bytes.get(offset..end).ok_or("Truncated ICO DWORD")?;
    Ok(u32::from_le_bytes(
        field.try_into().map_err(|_| "Invalid ICO DWORD")?,
    ))
}

fn icon_dimension(byte: u8) -> u32 {
    if byte == 0 { 256 } else { u32::from(byte) }
}

fn validate_payload(bits: &[u8], width: u32, height: u32) -> Result<(), String> {
    if bits.starts_with(b"\x89PNG\r\n\x1a\n") {
        if bits.len() < 33
            || &bits[12..16] != b"IHDR"
            || u32::from_be_bytes(bits[8..12].try_into().unwrap()) != 13
            || u32::from_be_bytes(bits[16..20].try_into().unwrap()) != width
            || u32::from_be_bytes(bits[20..24].try_into().unwrap()) != height
        {
            return Err("ICO PNG image dimensions/header do not match its directory entry".into());
        }
        return Ok(());
    }
    // Legacy ICO frames may hold DIBs rather than PNG-compressed pixels.
    let header = dword(bits, 0)? as usize;
    let (dib_width, dib_height) = match header {
        12 if bits.len() >= 12 => (u32::from(word(bits, 4)?), u32::from(word(bits, 6)?)),
        40..=124 if bits.len() >= header => {
            let w = dword(bits, 4)? as i32;
            let h = dword(bits, 8)? as i32;
            if w <= 0 || h == 0 {
                return Err("Invalid ICO DIB dimensions".into());
            }
            (w as u32, h.unsigned_abs())
        }
        _ => return Err("ICO image is neither a PNG nor a supported DIB".into()),
    };
    if dib_width != width || (dib_height != height && dib_height != height * 2) {
        return Err("ICO DIB image dimensions do not match its directory entry".into());
    }
    Ok(())
}

fn parse_ico(bytes: &[u8]) -> Result<Vec<IconImage<'_>>, String> {
    if bytes.len() < 6 || bytes.len() > MAX_ICO_SIZE || word(bytes, 0)? != 0 || word(bytes, 2)? != 1
    {
        return Err("Expected a valid Windows ICO file".into());
    }
    let count = usize::from(word(bytes, 4)?);
    if count == 0 || count > MAX_IMAGES {
        return Err("ICO must contain between one and 256 icon images".into());
    }
    let table_size = count
        .checked_mul(16)
        .and_then(|n| n.checked_add(6))
        .ok_or("ICO directory overflow")?;
    if table_size > bytes.len() {
        return Err("Truncated ICO directory".into());
    }
    let mut result = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for index in 0..count {
        let start = 6 + index * 16;
        let directory: [u8; 12] = bytes[start..start + 12]
            .try_into()
            .map_err(|_| "Invalid ICO entry")?;
        if directory[3] != 0 {
            return Err("ICO directory reserved byte must be zero".into());
        }
        let length =
            usize::try_from(dword(bytes, start + 8)?).map_err(|_| "ICO image size overflow")?;
        let offset =
            usize::try_from(dword(bytes, start + 12)?).map_err(|_| "ICO image offset overflow")?;
        let end = offset.checked_add(length).ok_or("ICO image end overflow")?;
        if length == 0 || offset < table_size || end > bytes.len() {
            return Err(format!("ICO image {} exceeds file bounds", index + 1));
        }
        let bits = &bytes[offset..end];
        validate_payload(
            bits,
            icon_dimension(directory[0]),
            icon_dimension(directory[1]),
        )?;
        ranges.push((offset, end));
        result.push(IconImage { directory, bits });
    }
    ranges.sort_unstable();
    // Exact shared payload references are harmless; partially overlapping images
    // are ambiguous directory entries and rejected.
    for pair in ranges.windows(2) {
        if pair[0] != pair[1] && pair[0].1 > pair[1].0 {
            return Err("Overlapping ICO image data".into());
        }
    }
    Ok(result)
}

fn push_word(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn push_dword(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn align_dword(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn resource(
    out: &mut Vec<u8>,
    kind: u16,
    name: u16,
    flags: u16,
    data: &[u8],
) -> Result<(), String> {
    align_dword(out);
    // The header is exactly 32 bytes with numeric resource type/name ordinals.
    // All fixed-size fields are little-endian per Win32's RESOURCEHEADER.
    let size = u32::try_from(data.len()).map_err(|_| "Resource too large")?;
    push_dword(out, size);
    push_dword(out, 32);
    push_word(out, 0xffff); // numeric type marker
    push_word(out, kind);
    push_word(out, 0xffff); // numeric name marker
    push_word(out, name);
    push_dword(out, 0); // DataVersion
    push_word(out, flags);
    push_word(out, 0); // neutral language
    push_dword(out, 0); // Version
    push_dword(out, 0); // Characteristics
    out.extend_from_slice(data);
    align_dword(out);
    Ok(())
}

fn make_resource(ico: &[u8]) -> Result<Vec<u8>, String> {
    let images = parse_ico(ico)?;
    let count = u16::try_from(images.len()).map_err(|_| "Too many icon images")?;
    let mut out = Vec::new();
    // Mandatory null .res record.
    resource(&mut out, 0, 0, 0, &[])?;
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    push_word(&mut group, 0);
    push_word(&mut group, 1);
    push_word(&mut group, count);
    for (index, image) in images.iter().enumerate() {
        let id = u16::try_from(index + 1).map_err(|_| "Too many icon IDs")?;
        resource(&mut out, RT_ICON, id, ICON_MEMORY_FLAGS, image.bits)?;
        // GRPICONDIR retains the first 12 ICO directory bytes and replaces the
        // DWORD image-file offset with this WORD resource identifier.
        group.extend_from_slice(&image.directory);
        push_word(&mut group, id);
    }
    resource(
        &mut out,
        RT_GROUP_ICON,
        GROUP_ICON_ID,
        ICON_MEMORY_FLAGS,
        &group,
    )?;
    Ok(out)
}

fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    // Preserve portable builds; the delivered Windows executable uses MSVC LINK.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let project =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing"));
    let path = project.join("assets").join("logo.ico");
    let size = fs::metadata(&path)
        .unwrap_or_else(|error| panic!("Cannot read FTX icon {}: {error}", path.display()))
        .len();
    assert!(size <= MAX_ICO_SIZE as u64, "FTX icon exceeds 32 MiB");
    let ico = fs::read(&path)
        .unwrap_or_else(|error| panic!("Cannot read FTX icon {}: {error}", path.display()));
    let resource =
        make_resource(&ico).unwrap_or_else(|error| panic!("Invalid FTX logo.ico: {error}"));
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing")).join("ftx-icon.res");
    let output = std::path::absolute(output).expect("Invalid icon resource output path");
    fs::write(&output, resource)
        .unwrap_or_else(|error| panic!("Cannot generate FTX icon resource: {error}"));
    // .res is a positional MSVC LINK input, not an /ASSEMBLYRESOURCE managed resource.
    println!("cargo:rustc-link-arg-bin=ftx={}", output.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ico_fixture() -> Vec<u8> {
        // 1×1 32bpp DIB: 40-byte header, one XOR pixel, one padded AND row.
        let mut bitmap = vec![0_u8; 48];
        bitmap[0..4].copy_from_slice(&40_u32.to_le_bytes());
        bitmap[4..8].copy_from_slice(&1_i32.to_le_bytes());
        bitmap[8..12].copy_from_slice(&2_i32.to_le_bytes());
        bitmap[12..14].copy_from_slice(&1_u16.to_le_bytes());
        bitmap[14..16].copy_from_slice(&32_u16.to_le_bytes());
        let mut ico = Vec::new();
        push_word(&mut ico, 0);
        push_word(&mut ico, 1);
        push_word(&mut ico, 1);
        ico.extend_from_slice(&[1, 1, 0, 0]);
        push_word(&mut ico, 1);
        push_word(&mut ico, 32);
        push_dword(&mut ico, bitmap.len() as u32);
        push_dword(&mut ico, 22);
        ico.extend_from_slice(&bitmap);
        ico
    }

    #[test]
    fn resource_header_and_group_are_linker_format() {
        let ico = ico_fixture();
        let res = make_resource(&ico).unwrap();
        assert_eq!(res.len() % 4, 0);
        assert_eq!(dword(&res, 0).unwrap(), 0);
        assert_eq!(dword(&res, 4).unwrap(), 32);
        assert_eq!(word(&res, 42).unwrap(), RT_ICON);
        assert_eq!(word(&res, 46).unwrap(), 1);
        assert_eq!(dword(&res, 32).unwrap(), 48);
        let group = 32 + 32 + 48;
        assert_eq!(dword(&res, group).unwrap(), 20);
        assert_eq!(word(&res, group + 10).unwrap(), RT_GROUP_ICON);
        assert_eq!(word(&res, group + 14).unwrap(), GROUP_ICON_ID);
        assert_eq!(&res[group + 32..group + 38], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(&res[group + 38..group + 50], &ico[6..18]);
        assert_eq!(word(&res, group + 50).unwrap(), 1);
    }

    #[test]
    fn invalid_ico_offsets_and_dimensions_are_rejected() {
        let mut ico = ico_fixture();
        ico[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(make_resource(&ico).is_err());
        let mut ico = ico_fixture();
        ico[6] = 32;
        assert!(make_resource(&ico).is_err());
        assert!(make_resource(&[]).is_err());
    }
}
