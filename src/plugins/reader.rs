//! Lecture séquentielle des en-têtes TES4, GRUP et des identifiants.
//! Un corps ordinaire, même compressé, est sauté sans allocation ni décodage.

use std::collections::HashSet;
use std::io::{self, BufReader, Read, Seek};

const HEADER: u64 = 24;
const MAX_HEADER_DATA: u32 = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const DELETED: u32 = 0x20;
const COMPRESSED: u32 = 0x0004_0000;

#[derive(Debug, Default)]
pub(super) struct Header {
    pub master: bool,
    pub masters: Vec<String>,
    pub declared: u32,
}

pub(super) struct Entry {
    pub signature: [u8; 4],
    pub raw: u32,
    pub deleted: bool,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn u32_at(bytes: &[u8], start: usize) -> u32 {
    u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
}

/// Les noms MAST sont des noms de fichiers. Ils ne sont jamais employés pour
/// ouvrir un chemin fourni par le plugin.
fn master_name(bytes: &[u8]) -> io::Result<String> {
    let bytes = bytes
        .strip_suffix(&[0])
        .ok_or_else(|| invalid("nom MAST sans terminaison"))?;
    if bytes.is_empty() || bytes.len() > 1024 {
        return Err(invalid("longueur du nom MAST incorrecte"));
    }
    let name = std::str::from_utf8(bytes)
        .map(String::from)
        .unwrap_or_else(|_| {
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(bytes)
                .0
                .into_owned()
        });
    if name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || name.trim().is_empty()
    {
        return Err(invalid("nom MAST incorrect"));
    }
    Ok(name)
}

fn fields(mut src: &[u8], master: bool) -> io::Result<Header> {
    let mut header = Header {
        master,
        ..Header::default()
    };
    let mut names = HashSet::new();
    let mut hedr = false;
    let mut extended = None;
    while !src.is_empty() {
        let Some((field, next)) = src.split_at_checked(6) else {
            return Err(invalid("sous-en-tête TES4 incomplet"));
        };
        let normal = u16::from_le_bytes([field[4], field[5]]) as usize;
        if &field[..4] == b"XXXX" && (extended.is_some() || normal != 4) {
            return Err(invalid("taille étendue XXXX incorrecte"));
        }
        let size = extended.take().unwrap_or(normal);
        let Some((body, rest)) = next.split_at_checked(size) else {
            return Err(invalid("sous-enregistrement TES4 tronqué"));
        };
        match &field[..4] {
            b"XXXX" => extended = Some(u32_at(body, 0) as usize),
            b"HEDR" => {
                if hedr || size != 12 {
                    return Err(invalid("champ HEDR incorrect ou en double"));
                }
                header.declared = u32_at(body, 4);
                hedr = true;
            }
            b"MAST" => {
                if header.masters.len() >= 254 {
                    return Err(invalid("plus de 254 maîtres déclarés"));
                }
                let value = master_name(body)?;
                if !names.insert(value.to_uppercase()) {
                    return Err(invalid("maître déclaré deux fois"));
                }
                header.masters.push(value);
            }
            _ => {}
        }
        src = rest;
    }
    if !hedr || extended.is_some() {
        return Err(invalid("en-tête incomplet (HEDR ou XXXX)"));
    }
    Ok(header)
}

pub(super) fn metadata<R: Read>(input: &mut R, len: u64) -> io::Result<(Header, u64)> {
    let mut bytes = [0; HEADER as usize];
    input.read_exact(&mut bytes)?;
    if &bytes[..4] != b"TES4" {
        return Err(invalid("signature TES4 absente"));
    }
    let size = u32_at(&bytes, 4);
    let flags = u32_at(&bytes, 8);
    if flags & COMPRESSED != 0 {
        return Err(invalid("en-tête TES4 compressé non pris en charge"));
    }
    let end = HEADER + u64::from(size);
    if end > len || size > MAX_HEADER_DATA {
        return Err(invalid("taille TES4 hors limites"));
    }
    let mut body = vec![0; size as usize];
    input.read_exact(&mut body)?;
    Ok((fields(&body, flags & 1 != 0)?, end))
}

/// Chaque en-tête doit tenir dans son groupe parent, pas seulement dans le fichier.
/// La taille d'un GRUP comprend ses 24 octets d'en-tête, celle d'un record les exclut.
pub(super) fn scan<R: Read + Seek>(
    input: &mut BufReader<R>,
    mut pos: u64,
    len: u64,
    mut emit: impl FnMut(Entry) -> io::Result<()>,
) -> io::Result<u64> {
    let mut ends = Vec::new();
    let mut count = 0;
    let mut buf = [0; HEADER as usize];
    while pos < len {
        while ends.last() == Some(&pos) {
            ends.pop();
        }
        let available = ends.last().copied().unwrap_or(len) - pos;
        if available < HEADER {
            return Err(invalid("en-tête incomplet en fin de groupe ou de fichier"));
        }
        input.read_exact(&mut buf)?;
        let size = u64::from(u32_at(&buf, 4));
        if &buf[..4] == b"GRUP" {
            if !(HEADER..=available).contains(&size) || ends.len() >= MAX_DEPTH {
                return Err(invalid("taille ou profondeur de GRUP incorrecte"));
            }
            ends.push(pos + size);
            pos += HEADER;
            count += 1;
            continue;
        }
        if size > available - HEADER {
            return Err(invalid("enregistrement hors du groupe ou tronqué"));
        }
        let signature: [u8; 4] = buf[..4].try_into().unwrap();
        if &signature == b"TES4" || !signature.iter().all(u8::is_ascii_graphic) {
            return Err(invalid("signature d’enregistrement incorrecte"));
        }
        emit(Entry {
            signature,
            raw: u32_at(&buf, 12),
            deleted: u32_at(&buf, 8) & DELETED != 0,
        })?;
        input.seek_relative(size as i64)?;
        pos += HEADER + size;
    }
    Ok(count)
}
