//! Replace the icon resources of a PE executable (the stub) with a
//! configured `.ico`, at pack time.
//!
//! The stub is copied into every setup package and again as
//! `uninstall.exe`, so replacing its `RT_ICON` / `RT_GROUP_ICON`
//! resources is what makes the setup file icon, the fallback
//! wizard window/taskbar icon and the uninstaller file icon show
//! the application icon instead of the DropKit default. The WinUI
//! front end is a separate process and gets the same icon at
//! runtime from the coordinator (see docs/前端协议.md).
//!
//! Safety rules, all checked before anything is written: the file
//! must be a PE32/PE32+ image with a resource section, no
//! certificate table and no overlay data. The rebuilt resource
//! section keeps its virtual address; raw data of sections stored
//! after it in the file is shifted by the size delta (their VAs do
//! not move), and file-offset fields that point past it (section
//! raw pointers, COFF symbol table, debug entries) are adjusted.
//! The new section must still fit the VA gap before the next
//! section. Other
//! resource types (version info, manifest, ...) are preserved
//! verbatim; only the icon group and its images are swapped. The
//! rebuilt section is re-parsed and the new group verified against
//! the source `.ico` before the result is returned. Anything that
//! does not fit these rules is a pack-time error, never a silent
//! no-op: a configured icon that does not apply must be loud.

use crate::error::{Error, Result};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
/// Language for the injected icon resources (en-US, the usual
/// resource language for icons; Windows picks it regardless of UI
/// language when it is the only one present).
const ICON_LANG: u32 = 0x0409;

fn bad(msg: impl Into<String>) -> Error {
    Error::Config(vec![format!("app.icon: {}", msg.into())])
}

fn u16_at(data: &[u8], off: usize) -> Result<u16> {
    data.get(off..off + 2)
        .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| bad("truncated PE file"))
}

fn u32_at(data: &[u8], off: usize) -> Result<u32> {
    data.get(off..off + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| bad("truncated PE file"))
}

fn put_u16(data: &mut [u8], off: usize, value: u16) {
    data[off..off + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(data: &mut [u8], off: usize, value: u32) {
    data[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn align_up(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment) * alignment
}

/// One image inside an `.ico` file.
#[derive(Debug, Clone, PartialEq)]
pub struct IcoImage {
    pub width: u8,
    pub height: u8,
    pub color_count: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub data: Vec<u8>,
}

/// Parse and sanity-check an `.ico` file (also used to validate a
/// configured icon at pack time even when it is only embedded).
pub fn parse_ico(data: &[u8]) -> Result<Vec<IcoImage>> {
    if data.len() < 6 || u16_at(data, 0)? != 0 || u16_at(data, 2)? != 1 {
        return Err(bad("not an .ico file (bad header)"));
    }
    let count = u16_at(data, 4)? as usize;
    if count == 0 || count > 64 {
        return Err(bad(format!(".ico declares {count} images")));
    }
    let mut images = Vec::with_capacity(count);
    for i in 0..count {
        let entry = 6 + i * 16;
        let bytes = data
            .get(entry..entry + 16)
            .ok_or_else(|| bad("truncated .ico directory"))?;
        let size = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let image = data
            .get(offset..offset + size)
            .ok_or_else(|| bad(".ico image data out of bounds"))?;
        if image.is_empty() {
            return Err(bad(".ico image is empty"));
        }
        images.push(IcoImage {
            width: bytes[0],
            height: bytes[1],
            color_count: bytes[2],
            planes: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            bit_count: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            data: image.to_vec(),
        });
    }
    Ok(images)
}

/// A resource leaf: (type, name, language) plus its bytes. Names
/// are numeric ids or UTF-16 strings, as in the resource tree.
#[derive(Debug, Clone, PartialEq)]
enum ResName {
    Id(u32),
    Named(Vec<u16>),
}

#[derive(Debug, Clone)]
struct Resource {
    type_name: ResName,
    name: ResName,
    lang: ResName,
    codepage: u32,
    data: Vec<u8>,
}

struct PeLayout {
    coff_header: usize,
    optional_header: usize,
    section_table: usize,
    section_count: usize,
    file_alignment: u32,
    /// Index of the section holding the resource directory.
    rsrc_section: usize,
    rsrc_rva: u32,
}

fn parse_layout(pe: &[u8]) -> Result<PeLayout> {
    if pe.len() < 0x40 || &pe[0..2] != b"MZ" {
        return Err(bad("stub is not a PE executable (no MZ header)"));
    }
    let pe_off = u32_at(pe, 0x3c)? as usize;
    if pe.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Err(bad("stub is not a PE executable (no PE signature)"));
    }
    let coff = pe_off + 4;
    let section_count = u16_at(pe, coff + 2)? as usize;
    let optional_size = u16_at(pe, coff + 16)? as usize;
    let optional = coff + 20;
    let magic = u16_at(pe, optional)?;
    // Data directory offset differs between PE32 (96) and PE32+ (112).
    let dirs = match magic {
        0x10b => optional + 96,
        0x20b => optional + 112,
        _ => return Err(bad(format!("unknown PE optional header magic {magic:#x}"))),
    };
    if optional + optional_size < dirs + 5 * 8 {
        return Err(bad("PE optional header too small for data directories"));
    }
    let section_alignment = u32_at(pe, optional + 32)?;
    let file_alignment = u32_at(pe, optional + 36)?;
    if section_alignment == 0 || file_alignment == 0 {
        return Err(bad("PE alignment fields are zero"));
    }
    // Certificate table (directory 4) must be empty: rewriting the
    // tail of a signed file would invalidate the signature anyway.
    let cert_size = u32_at(pe, dirs + 4 * 8 + 4)?;
    if cert_size != 0 {
        return Err(bad(
            "stub is Authenticode-signed; icon replacement would break the signature",
        ));
    }
    let rsrc_rva = u32_at(pe, dirs + 2 * 8)?;
    let rsrc_size = u32_at(pe, dirs + 2 * 8 + 4)?;
    if rsrc_rva == 0 || rsrc_size == 0 {
        return Err(bad("stub has no resource section to replace the icon in"));
    }
    let section_table = optional + optional_size;
    let mut rsrc_section = None;
    for i in 0..section_count {
        let off = section_table + i * 40;
        let virtual_size = u32_at(pe, off + 8)?;
        let virtual_address = u32_at(pe, off + 12)?;
        if rsrc_rva >= virtual_address && rsrc_rva < virtual_address + virtual_size.max(1) {
            rsrc_section = Some(i);
        }
    }
    let rsrc_section =
        rsrc_section.ok_or_else(|| bad("resource directory is not inside any section"))?;
    Ok(PeLayout {
        coff_header: coff,
        optional_header: optional,
        section_table,
        section_count,
        file_alignment,
        rsrc_section,
        rsrc_rva,
    })
}

fn section_field(pe: &[u8], layout: &PeLayout, index: usize, field: usize) -> Result<u32> {
    u32_at(pe, layout.section_table + index * 40 + field)
}

/// Walk the existing resource tree collecting every leaf.
fn collect_resources(pe: &[u8], layout: &PeLayout) -> Result<Vec<Resource>> {
    let raw_ptr = section_field(pe, layout, layout.rsrc_section, 20)? as usize;
    let raw_size = section_field(pe, layout, layout.rsrc_section, 16)? as usize;
    let virtual_address = section_field(pe, layout, layout.rsrc_section, 12)?;
    let section = pe
        .get(raw_ptr..raw_ptr + raw_size)
        .ok_or_else(|| bad("resource section extends past end of stub"))?;
    // Directory offsets are relative to the resource section start
    // in the file; the directory itself may not start at offset 0.
    let dir_base = (layout.rsrc_rva - virtual_address) as usize;

    fn read_name(section: &[u8], raw: u32) -> Result<ResName> {
        if raw & 0x8000_0000 == 0 {
            return Ok(ResName::Id(raw & 0xffff));
        }
        let off = (raw & 0x7fff_ffff) as usize;
        let len = section
            .get(off..off + 2)
            .map(|b| u16::from_le_bytes(b.try_into().unwrap()) as usize)
            .ok_or_else(|| bad("resource name string out of bounds"))?;
        let mut name = Vec::with_capacity(len);
        for i in 0..len {
            let at = off + 2 + i * 2;
            let unit = section
                .get(at..at + 2)
                .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
                .ok_or_else(|| bad("resource name string out of bounds"))?;
            name.push(unit);
        }
        Ok(ResName::Named(name))
    }

    fn walk(
        section: &[u8],
        dir_off: usize,
        depth: usize,
        path: &mut Vec<ResName>,
        out: &mut Vec<Resource>,
    ) -> Result<()> {
        if depth > 3 {
            return Err(bad("resource tree deeper than type/name/language"));
        }
        let named = section
            .get(dir_off + 12..dir_off + 14)
            .map(|b| u16::from_le_bytes(b.try_into().unwrap()) as usize)
            .ok_or_else(|| bad("resource directory out of bounds"))?;
        let ids = section
            .get(dir_off + 14..dir_off + 16)
            .map(|b| u16::from_le_bytes(b.try_into().unwrap()) as usize)
            .ok_or_else(|| bad("resource directory out of bounds"))?;
        for i in 0..named + ids {
            let entry = dir_off + 16 + i * 8;
            let raw_name = section
                .get(entry..entry + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                .ok_or_else(|| bad("resource entry out of bounds"))?;
            let raw_target = section
                .get(entry + 4..entry + 8)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                .ok_or_else(|| bad("resource entry out of bounds"))?;
            path.push(read_name(section, raw_name)?);
            if raw_target & 0x8000_0000 != 0 {
                walk(
                    section,
                    (raw_target & 0x7fff_ffff) as usize,
                    depth + 1,
                    path,
                    out,
                )?;
            } else {
                if path.len() != 3 {
                    return Err(bad("resource leaf above language level"));
                }
                let data_entry = raw_target as usize;
                let get32 = |off: usize| -> Result<u32> {
                    section
                        .get(off..off + 4)
                        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                        .ok_or_else(|| bad("resource data entry out of bounds"))
                };
                let data_rva = get32(data_entry)?;
                let data_size = get32(data_entry + 4)? as usize;
                let codepage = get32(data_entry + 8)?;
                out.push(Resource {
                    type_name: path[0].clone(),
                    name: path[1].clone(),
                    lang: path[2].clone(),
                    codepage,
                    // Filled by the caller, which knows the section VA.
                    data: {
                        let mut marker = Vec::with_capacity(8);
                        marker.extend_from_slice(&data_rva.to_le_bytes());
                        marker.extend_from_slice(&(data_size as u32).to_le_bytes());
                        marker
                    },
                });
            }
            path.pop();
        }
        Ok(())
    }

    let mut resources = Vec::new();
    walk(section, dir_base, 0, &mut Vec::new(), &mut resources)?;
    // Resolve the (rva, size) markers into actual bytes.
    for resource in &mut resources {
        let data_rva = u32::from_le_bytes(resource.data[0..4].try_into().unwrap());
        let data_size = u32::from_le_bytes(resource.data[4..8].try_into().unwrap()) as usize;
        let data_off = data_rva
            .checked_sub(virtual_address)
            .ok_or_else(|| bad("resource data RVA outside the resource section"))?
            as usize;
        resource.data = section
            .get(data_off..data_off + data_size)
            .ok_or_else(|| bad("resource data extends past the resource section"))?
            .to_vec();
    }
    Ok(resources)
}

/// Serialize a resource tree for `resources` at section RVA
/// `section_rva`. Entries are sorted the way the PE spec requires
/// (named before ids, ids ascending) at every level.
fn build_resource_section(resources: &[Resource], section_rva: u32) -> Vec<u8> {
    use std::collections::BTreeMap;

    // Group type -> name -> lang -> resource index.
    type ByLang = BTreeMap<(u8, u32, Vec<u16>), usize>;
    type ByName = BTreeMap<(u8, u32, Vec<u16>), ByLang>;
    let key = |name: &ResName| -> (u8, u32, Vec<u16>) {
        match name {
            // Named entries sort before id entries.
            ResName::Named(units) => (0, 0, units.clone()),
            ResName::Id(id) => (1, *id, Vec::new()),
        }
    };
    let mut tree: BTreeMap<(u8, u32, Vec<u16>), ByName> = BTreeMap::new();
    for (index, resource) in resources.iter().enumerate() {
        tree.entry(key(&resource.type_name))
            .or_default()
            .entry(key(&resource.name))
            .or_default()
            .insert(key(&resource.lang), index);
    }

    // Layout: directories (root, then per type, then per name),
    // data entries, name strings, then leaf data (8-aligned).
    let dir_size = |entries: usize| 16 + entries * 8;
    let mut offset = dir_size(tree.len());
    let mut type_dir_off = Vec::new();
    for by_name in tree.values() {
        type_dir_off.push(offset);
        offset += dir_size(by_name.len());
    }
    let mut name_dir_off: Vec<Vec<usize>> = Vec::new();
    for by_name in tree.values() {
        let mut row = Vec::new();
        for by_lang in by_name.values() {
            row.push(offset);
            offset += dir_size(by_lang.len());
        }
        name_dir_off.push(row);
    }
    let data_entries_off = offset;
    offset += resources.len() * 16;
    // Name strings, de-duplicated by content.
    let mut string_off: BTreeMap<Vec<u16>, usize> = BTreeMap::new();
    for resource in resources {
        for name in [&resource.type_name, &resource.name, &resource.lang] {
            if let ResName::Named(units) = name {
                string_off.entry(units.clone()).or_insert_with(|| {
                    let at = offset;
                    offset += 2 + units.len() * 2;
                    at
                });
            }
        }
    }
    offset = align_up(offset as u32, 8) as usize;
    let mut data_off = Vec::with_capacity(resources.len());
    for resource in resources {
        data_off.push(offset);
        offset += align_up(resource.data.len() as u32, 8) as usize;
    }

    let mut out = vec![0u8; offset];
    let write_dir = |out: &mut [u8], at: usize, named: usize, ids: usize| {
        put_u16(out, at + 12, named as u16);
        put_u16(out, at + 14, ids as u16);
    };
    let name_field = |name: &ResName| -> u32 {
        match name {
            ResName::Id(id) => *id,
            ResName::Named(units) => 0x8000_0000 | string_off[units] as u32,
        }
    };
    let counts = |keys: &mut dyn Iterator<Item = &(u8, u32, Vec<u16>)>| {
        let (mut named, mut ids) = (0usize, 0usize);
        for key in keys {
            if key.0 == 0 {
                named += 1;
            } else {
                ids += 1;
            }
        }
        (named, ids)
    };

    let (named, ids) = counts(&mut tree.keys());
    write_dir(&mut out, 0, named, ids);
    let mut data_entry_index = 0usize;
    // Data entries are written in tree order; remember each
    // resource's entry offset for the language directory.
    let mut entry_off_by_resource = vec![0usize; resources.len()];
    for by_name in tree.values() {
        for by_lang in by_name.values() {
            for &index in by_lang.values() {
                entry_off_by_resource[index] = data_entries_off + data_entry_index * 16;
                data_entry_index += 1;
            }
        }
    }

    for (type_index, (type_key, by_name)) in tree.iter().enumerate() {
        let entry = 16 + type_index * 8;
        let type_name = resources[by_name
            .values()
            .next()
            .unwrap()
            .values()
            .next()
            .copied()
            .unwrap()]
        .type_name
        .clone();
        let _ = type_key;
        put_u32(&mut out, entry, name_field(&type_name));
        put_u32(
            &mut out,
            entry + 4,
            0x8000_0000 | type_dir_off[type_index] as u32,
        );
        let (named, ids) = counts(&mut by_name.keys());
        write_dir(&mut out, type_dir_off[type_index], named, ids);
        for (name_index, by_lang) in by_name.values().enumerate() {
            let entry = type_dir_off[type_index] + 16 + name_index * 8;
            let first = resources[*by_lang.values().next().unwrap()].clone();
            put_u32(&mut out, entry, name_field(&first.name));
            put_u32(
                &mut out,
                entry + 4,
                0x8000_0000 | name_dir_off[type_index][name_index] as u32,
            );
            let (named, ids) = counts(&mut by_lang.keys());
            write_dir(&mut out, name_dir_off[type_index][name_index], named, ids);
            for (lang_index, &index) in by_lang.values().enumerate() {
                let entry = name_dir_off[type_index][name_index] + 16 + lang_index * 8;
                put_u32(&mut out, entry, name_field(&resources[index].lang));
                put_u32(&mut out, entry + 4, entry_off_by_resource[index] as u32);
            }
        }
    }
    for (index, resource) in resources.iter().enumerate() {
        let entry = entry_off_by_resource[index];
        put_u32(&mut out, entry, section_rva + data_off[index] as u32);
        put_u32(&mut out, entry + 4, resource.data.len() as u32);
        put_u32(&mut out, entry + 8, resource.codepage);
        out[data_off[index]..data_off[index] + resource.data.len()].copy_from_slice(&resource.data);
    }
    for (units, at) in &string_off {
        put_u16(&mut out, *at, units.len() as u16);
        for (i, unit) in units.iter().enumerate() {
            put_u16(&mut out, at + 2 + i * 2, *unit);
        }
    }
    out
}

/// Standard PE checksum: folded sum of 16-bit words (the
/// checksum field itself counted as zero) plus the file length.
fn pe_checksum(data: &[u8], checksum_off: usize) -> u32 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        if i != checksum_off && i != checksum_off + 2 {
            sum += u16::from_le_bytes([data[i], data[i + 1]]) as u32;
            sum = (sum & 0xffff) + (sum >> 16);
        }
        i += 2;
    }
    if i < data.len() {
        sum += data[i] as u32;
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum = (sum & 0xffff) + (sum >> 16);
    sum + data.len() as u32
}

/// Replace the icon resources of `stub` with the images from
/// `ico`. Returns the rewritten stub bytes; the payload is
/// appended after them by the caller as usual.
pub fn replace_pe_icon(stub: &[u8], ico: &[u8]) -> Result<Vec<u8>> {
    let images = parse_ico(ico)?;
    let layout = parse_layout(stub)?;
    let rsrc = layout.rsrc_section;
    let virtual_address = section_field(stub, &layout, rsrc, 12)?;
    let raw_size = section_field(stub, &layout, rsrc, 16)?;
    let raw_ptr = section_field(stub, &layout, rsrc, 20)?;

    // Sections stored after the resource section in the file are
    // shifted by the size delta below; sections must not overlap
    // the resource section's raw range, and there must be no
    // overlay data past the last section.
    let rsrc_raw_end = raw_ptr + raw_size;
    if rsrc_raw_end as usize > stub.len() {
        return Err(bad("resource section extends past end of stub"));
    }
    let mut last_raw_end = rsrc_raw_end;
    // First VA after the resource section bounds how far the
    // rebuilt section may grow in memory.
    let mut va_limit = u32_at(stub, layout.optional_header + 56)?; // SizeOfImage
    for i in 0..layout.section_count {
        if i == rsrc {
            continue;
        }
        let va = section_field(stub, &layout, i, 12)?;
        let ptr = section_field(stub, &layout, i, 20)?;
        let size = section_field(stub, &layout, i, 16)?;
        if va > virtual_address && va < va_limit {
            va_limit = va;
        }
        if size > 0 {
            if ptr < rsrc_raw_end && ptr + size > raw_ptr {
                return Err(bad(
                    "stub sections overlap the resource section; refusing to rewrite it",
                ));
            }
            last_raw_end = last_raw_end.max(ptr + size);
        }
    }
    let tail = stub
        .get(last_raw_end as usize..)
        .ok_or_else(|| bad("stub sections extend past end of file"))?;
    if tail.iter().any(|b| *b != 0) {
        return Err(bad(
            "stub has overlay data after its sections; refusing to rewrite it",
        ));
    }

    let mut resources: Vec<Resource> = collect_resources(stub, &layout)?
        .into_iter()
        .filter(
            |r| !matches!(&r.type_name, ResName::Id(id) if *id == RT_ICON || *id == RT_GROUP_ICON),
        )
        .collect();

    // Group directory: ICONDIR + one entry per image, with the
    // resource id of each RT_ICON in place of the file offset.
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (i, image) in images.iter().enumerate() {
        group.push(image.width);
        group.push(image.height);
        group.push(image.color_count);
        group.push(0);
        group.extend_from_slice(&image.planes.to_le_bytes());
        group.extend_from_slice(&image.bit_count.to_le_bytes());
        group.extend_from_slice(&(image.data.len() as u32).to_le_bytes());
        group.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }
    for (i, image) in images.iter().enumerate() {
        resources.push(Resource {
            type_name: ResName::Id(RT_ICON),
            name: ResName::Id((i + 1) as u32),
            lang: ResName::Id(ICON_LANG),
            codepage: 0,
            data: image.data.clone(),
        });
    }
    resources.push(Resource {
        type_name: ResName::Id(RT_GROUP_ICON),
        name: ResName::Id(1),
        lang: ResName::Id(ICON_LANG),
        codepage: 0,
        data: group,
    });

    let section = build_resource_section(&resources, virtual_address);
    if virtual_address + section.len() as u32 > va_limit {
        return Err(bad(format!(
            "icon does not fit the stub resource section ({} bytes needed, {} available); use a smaller .ico",
            section.len(),
            va_limit - virtual_address
        )));
    }
    // Never shrink the raw section: when the rebuilt resources
    // fit the old raw space, write them in place and shift
    // nothing. Only a larger icon splices the tail of the file.
    let new_raw_size = align_up(section.len() as u32, layout.file_alignment).max(raw_size);
    let delta = new_raw_size as i64 - raw_size as i64;
    // Splice: everything before the resource section, the rebuilt
    // section, then the rest of the file shifted by delta.
    let mut out = stub[..raw_ptr as usize].to_vec();
    out.extend_from_slice(&section);
    out.resize(raw_ptr as usize + new_raw_size as usize, 0);
    out.extend_from_slice(&stub[rsrc_raw_end as usize..]);

    // Patch headers: section sizes and resource directory size,
    // never shrinking either below the original when the rebuilt
    // section fits. SizeOfImage is unchanged: no section VA moves.
    let section_header = layout.section_table + rsrc * 40;
    let old_virtual_size = section_field(stub, &layout, rsrc, 8)?;
    put_u32(
        &mut out,
        section_header + 8,
        old_virtual_size.max(section.len() as u32),
    );
    put_u32(&mut out, section_header + 16, new_raw_size);
    let dirs = layout.optional_header
        + if u16_at(stub, layout.optional_header)? == 0x20b {
            112
        } else {
            96
        };
    put_u32(&mut out, dirs + 2 * 8, virtual_address);
    let old_dir_size = u32_at(stub, dirs + 2 * 8 + 4)?;
    put_u32(
        &mut out,
        dirs + 2 * 8 + 4,
        old_dir_size.max(section.len() as u32),
    );
    if delta != 0 {
        let shift = |value: u32| -> u32 {
            if value >= rsrc_raw_end {
                (value as i64 + delta) as u32
            } else {
                value
            }
        };
        // Raw pointers (and COFF relocation/line-number pointers)
        // of sections stored after the resource section.
        for i in 0..layout.section_count {
            if i == rsrc {
                continue;
            }
            let header = layout.section_table + i * 40;
            for field in [20usize, 24, 28] {
                let value = u32_at(stub, header + field)?;
                if value != 0 {
                    put_u32(&mut out, header + field, shift(value));
                }
            }
        }
        // COFF symbol table pointer.
        let symtab = u32_at(stub, layout.coff_header + 8)?;
        if symtab != 0 {
            put_u32(&mut out, layout.coff_header + 8, shift(symtab));
        }
        // Debug directory entries carry a file offset
        // (PointerToRawData) next to their RVA; adjust the ones
        // pointing past the resource section.
        let debug_rva = u32_at(stub, dirs + 6 * 8)?;
        let debug_size = u32_at(stub, dirs + 6 * 8 + 4)? as usize;
        if debug_rva != 0 && debug_size >= 28 {
            for i in 0..layout.section_count {
                let va = section_field(stub, &layout, i, 12)?;
                let vsize = section_field(stub, &layout, i, 8)?;
                let ptr = section_field(stub, &layout, i, 20)?;
                if debug_rva >= va && debug_rva < va + vsize.max(1) {
                    let entries_off = (ptr + (debug_rva - va)) as usize;
                    for entry in 0..debug_size / 28 {
                        let field = entries_off + entry * 28 + 24;
                        let value = u32_at(stub, field)?;
                        if value != 0 && value >= rsrc_raw_end {
                            // The entry itself may have shifted.
                            let out_field = if field >= rsrc_raw_end as usize {
                                (field as i64 + delta) as usize
                            } else {
                                field
                            };
                            put_u32(&mut out, out_field, shift(value));
                        }
                    }
                    break;
                }
            }
        }
    }

    // Recompute the PE checksum over the rewritten image instead
    // of leaving the linker's (now stale) value or zero.
    put_u32(&mut out, layout.optional_header + 64, 0);
    let checksum = pe_checksum(&out, layout.optional_header + 64);
    put_u32(&mut out, layout.optional_header + 64, checksum);

    // Verify by re-parsing what we produced: the group must be
    // there and every image byte-identical to the source .ico.
    let check_layout = parse_layout(&out)?;
    let found = collect_resources(&out, &check_layout)?;
    let group = found
        .iter()
        .find(|r| r.type_name == ResName::Id(RT_GROUP_ICON))
        .ok_or_else(|| bad("rewritten stub lost the icon group"))?;
    if group.data.len() != 6 + images.len() * 14 {
        return Err(bad("rewritten stub icon group has the wrong size"));
    }
    for (i, image) in images.iter().enumerate() {
        let entry = found
            .iter()
            .find(|r| r.type_name == ResName::Id(RT_ICON) && r.name == ResName::Id((i + 1) as u32))
            .ok_or_else(|| bad("rewritten stub lost an icon image"))?;
        if entry.data != image.data {
            return Err(bad("rewritten stub icon image differs from the .ico"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ico(color: u8) -> Vec<u8> {
        // Two PNG-ish images (content is opaque to the rewriter).
        let img1 = vec![color; 40];
        let img2 = vec![color.wrapping_add(1); 90];
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&2u16.to_le_bytes());
        let mut offset = 6 + 2 * 16;
        for (size, data) in [(16u8, &img1), (32u8, &img2)] {
            ico.push(size);
            ico.push(size);
            ico.push(0);
            ico.push(0);
            ico.extend_from_slice(&1u16.to_le_bytes());
            ico.extend_from_slice(&32u16.to_le_bytes());
            ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
            ico.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += data.len();
        }
        ico.extend_from_slice(&img1);
        ico.extend_from_slice(&img2);
        ico
    }

    /// Minimal PE32+ with one .text and a trailing .rsrc holding an
    /// old icon plus a version resource that must survive.
    fn make_pe() -> Vec<u8> {
        let resources = vec![
            Resource {
                type_name: ResName::Id(RT_ICON),
                name: ResName::Id(1),
                lang: ResName::Id(ICON_LANG),
                codepage: 0,
                data: vec![0xAA; 24],
            },
            Resource {
                type_name: ResName::Id(RT_GROUP_ICON),
                name: ResName::Id(1),
                lang: ResName::Id(ICON_LANG),
                codepage: 0,
                data: vec![0xBB; 20],
            },
            Resource {
                type_name: ResName::Id(16), // RT_VERSION
                name: ResName::Id(1),
                lang: ResName::Id(ICON_LANG),
                codepage: 0,
                data: b"version-info".to_vec(),
            },
        ];
        let rsrc = build_resource_section(&resources, 0x2000);
        let rsrc_raw = align_up(rsrc.len() as u32, 0x200);
        let mut pe = vec![0u8; 0x400 + 0x200 + rsrc_raw as usize];
        pe[0..2].copy_from_slice(b"MZ");
        put_u32(&mut pe, 0x3c, 0x80);
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        put_u16(&mut pe, coff, 0x8664);
        put_u16(&mut pe, coff + 2, 2); // sections
        put_u16(&mut pe, coff + 16, 240); // optional header size
        let optional = coff + 20;
        put_u16(&mut pe, optional, 0x20b);
        put_u32(&mut pe, optional + 32, 0x1000); // section alignment
        put_u32(&mut pe, optional + 36, 0x200); // file alignment
        put_u32(&mut pe, optional + 56, 0x3000); // size of image
        put_u32(&mut pe, optional + 108, 16); // number of dirs
        let dirs = optional + 112;
        put_u32(&mut pe, dirs + 2 * 8, 0x2000);
        put_u32(&mut pe, dirs + 2 * 8 + 4, rsrc.len() as u32);
        let table = optional + 240;
        // .text at RVA 0x1000, raw 0x400..0x600
        pe[table..table + 5].copy_from_slice(b".text");
        put_u32(&mut pe, table + 8, 0x100);
        put_u32(&mut pe, table + 12, 0x1000);
        put_u32(&mut pe, table + 16, 0x200);
        put_u32(&mut pe, table + 20, 0x400);
        // .rsrc at RVA 0x2000, raw 0x600..
        pe[table + 40..table + 45].copy_from_slice(b".rsrc");
        put_u32(&mut pe, table + 40 + 8, rsrc.len() as u32);
        put_u32(&mut pe, table + 40 + 12, 0x2000);
        put_u32(&mut pe, table + 40 + 16, rsrc_raw);
        put_u32(&mut pe, table + 40 + 20, 0x600);
        pe[0x600..0x600 + rsrc.len()].copy_from_slice(&rsrc);
        pe
    }

    #[test]
    fn replaces_icon_and_keeps_other_resources() {
        let pe = make_pe();
        let ico = make_ico(0x42);
        let out = replace_pe_icon(&pe, &ico).unwrap();
        let layout = parse_layout(&out).unwrap();
        let found = collect_resources(&out, &layout).unwrap();
        let version = found
            .iter()
            .find(|r| r.type_name == ResName::Id(16))
            .expect("version resource preserved");
        assert_eq!(version.data, b"version-info");
        let images = parse_ico(&ico).unwrap();
        for (i, image) in images.iter().enumerate() {
            let entry = found
                .iter()
                .find(|r| {
                    r.type_name == ResName::Id(RT_ICON) && r.name == ResName::Id((i + 1) as u32)
                })
                .unwrap();
            assert_eq!(entry.data, image.data);
        }
        // Old icon bytes are gone.
        assert!(!found.iter().any(|r| r.data == vec![0xAA; 24]));
    }

    #[test]
    fn shifts_sections_after_rsrc() {
        // Real stubs (MSVC linker) put .reloc after .rsrc in the
        // file. Growing .rsrc must shift it, adjust its raw
        // pointer, and keep its bytes intact.
        let mut pe = make_pe();
        let reloc_raw = pe.len();
        pe.resize(reloc_raw + 0x200, 0);
        pe[reloc_raw..reloc_raw + 6].copy_from_slice(b"RELOC!");
        let coff = 0x84;
        put_u16(&mut pe, coff + 2, 3); // sections
        let optional = coff + 20;
        put_u32(&mut pe, optional + 56, 0x4000); // size of image
        let table = optional + 240;
        pe[table + 80..table + 86].copy_from_slice(b".reloc");
        put_u32(&mut pe, table + 80 + 8, 0x100);
        put_u32(&mut pe, table + 80 + 12, 0x3000);
        put_u32(&mut pe, table + 80 + 16, 0x200);
        put_u32(&mut pe, table + 80 + 20, reloc_raw as u32);

        // A bigger icon forces the resource section to grow.
        let img = vec![0x7Fu8; 900];
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.push(48);
        ico.push(48);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&img);

        let out = replace_pe_icon(&pe, &ico).unwrap();
        let layout = parse_layout(&out).unwrap();
        let new_reloc_ptr = section_field(&out, &layout, 2, 20).unwrap() as usize;
        assert!(new_reloc_ptr > reloc_raw, "reloc raw pointer shifted");
        assert_eq!(&out[new_reloc_ptr..new_reloc_ptr + 6], b"RELOC!");
        let found = collect_resources(&out, &layout).unwrap();
        let entry = found
            .iter()
            .find(|r| r.type_name == ResName::Id(RT_ICON))
            .unwrap();
        assert_eq!(entry.data, img);
    }

    #[test]
    fn rejects_non_pe_and_bad_ico() {
        assert!(replace_pe_icon(b"STUB", &make_ico(1)).is_err());
        assert!(replace_pe_icon(&make_pe(), b"not an icon").is_err());
        assert!(parse_ico(&[]).is_err());
    }

    #[test]
    fn rejects_overlay_after_rsrc() {
        let mut pe = make_pe();
        pe.extend_from_slice(b"overlay");
        assert!(replace_pe_icon(&pe, &make_ico(1)).is_err());
    }
}
