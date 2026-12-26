//! FOS New Vegas v48. Champs vérifiés sur les fichiers Steam et recoupés avec
//! https://github.com/nrnelson/fnv-save-explorer/blob/main/SPEC.md (sections 4a–4j).
//! Les références persistantes du jeu sont numérotées à partir de 1. Le fichier
//! original reste le support des blocs opaques, jamais la destination d'écriture.
use super::{Info, Result, State};
use crate::formats::esm::load_order::official_rank;
use crate::{Character, EsmContents, script};
use encoding_rs::WINDOWS_1252;
use std::collections::HashMap;
use std::ops::Range;

pub const MAGIC: &[u8] = b"FO3SAVEGAME";
const MOJAVE: u32 = 0xda726;
const LIMIT: usize = 0x3fffff;

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or("taille FOS invalide")?;
        let data = self.b.get(self.p..end).ok_or("bloc FOS tronqué")?;
        self.p = end;
        Ok(data)
    }
    fn bar(&mut self) -> Result<()> {
        if self.take(1)? != b"|" {
            return Err(format!("séparateur FOS absent à {}", self.p - 1));
        }
        Ok(())
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn num(&mut self, n: usize) -> Result<u32> {
        let mut v = [0; 4];
        v[..n].copy_from_slice(self.take(n)?);
        Ok(u32::from_le_bytes(v))
    }
    fn field(&mut self, n: usize) -> Result<u32> {
        let v = self.num(n)?;
        self.bar()?;
        Ok(v)
    }
    fn count(&mut self) -> Result<usize> {
        let tag = self.b.get(self.p).ok_or("compteur FOS absent")? & 3;
        let width = match tag {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => return Err("compteur FOS réservé".into()),
        };
        Ok((self.field(width)? >> 2) as usize)
    }
    fn text(&mut self) -> Result<String> {
        let n = self.field(2)? as usize;
        let s = WINDOWS_1252
            .decode_without_bom_handling(self.take(n)?)
            .0
            .into_owned();
        self.bar()?;
        Ok(s)
    }
    fn reference(&mut self, ids: &[u32]) -> Result<u32> {
        let r = self.take(3)?;
        let key = u32::from_be_bytes([0, r[0], r[1], r[2]]);
        match key >> 22 {
            0 if key == 0 => Ok(0),
            0 => ids
                .get(key as usize - 1)
                .copied()
                .ok_or_else(|| "référence FOS hors table".into()),
            2 => Ok(0xff000000 | (key & LIMIT as u32)),
            _ => Err("type de référence FOS inconnu".into()),
        }
    }
}

fn string(s: &str) -> Result<Vec<u8>> {
    let (b, _, loss) = WINDOWS_1252.encode(s);
    if loss || b.len() > 65535 || s.contains('\0') {
        return Err("texte non représentable en Windows-1252".into());
    }
    let mut v = (b.len() as u16).to_le_bytes().to_vec();
    v.push(b'|');
    v.extend_from_slice(&b);
    v.push(b'|');
    Ok(v)
}
fn float(b: &[u8], i: usize) -> Result<f32> {
    let f = f32::from_le_bytes(
        b.get(i..i + 4)
            .ok_or("flottant tronqué")?
            .try_into()
            .unwrap(),
    );
    if !f.is_finite() {
        return Err("flottant FOS non fini".into());
    }
    Ok(f)
}
fn put(b: &mut [u8], i: usize, x: u32) {
    b[i..i + 4].copy_from_slice(&x.to_le_bytes())
}

struct Header {
    info: Info,
    number: u32,
    title: String,
    size: (u32, u32),
    image: Range<usize>,
}
fn header(b: &[u8]) -> Result<Header> {
    let mut r = Reader { b, p: 0 };
    if r.take(11)? != MAGIC {
        return Err("signature FOS absente".into());
    }
    let end = 15 + r.num(4)? as usize;
    if r.field(4)? != 48 {
        return Err("version FOS non prise en charge (New Vegas v48 attendu)".into());
    }
    r.take(64)?;
    r.bar()?;
    let (w, h) = (r.field(4)?, r.field(4)?);
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return Err("dimensions FOS invalides".into());
    }
    let number = r.field(4)?;
    let name = r.text()?;
    let title = r.text()?;
    let level = r.field(4)?;
    let location = r.text()?;
    let time = r.text()?;
    if end != r.p || name.is_empty() || !(1..=10000).contains(&level) {
        return Err("en-tête FOS incohérent".into());
    }
    let info = Info {
        auto: None,
        name,
        level,
        location,
        time,
    };
    Ok(Header {
        info,
        number,
        title,
        size: (w, h),
        image: end..end + (w * h * 3) as usize,
    })
}

pub(super) fn info(b: &[u8]) -> Result<Info> {
    Ok(header(b)?.info)
}
pub(super) fn thumbnail(b: &[u8]) -> Result<image::RgbImage> {
    let h = header(b)?;
    image::RgbImage::from_raw(
        h.size.0,
        h.size.1,
        b.get(h.image).ok_or("aperçu tronqué")?.to_vec(),
    )
    .ok_or("aperçu FOS invalide".into())
}

#[derive(Clone, Copy)]
struct Record {
    len_at: usize,
    data: usize,
    end: usize,
    flags: u32,
}
struct Layout {
    h: Header,
    table: usize,
    offsets: [usize; 5],
    /// Les FormID cités, traduits dans nos rangs.
    ids: Vec<u32>,
    /// Le rang que chaque plugin de la partie porte chez nous, dans l'ordre où elle les nomme.
    plugins: Vec<u32>,
    location: usize,
    globals: HashMap<u32, usize>,
    quests: HashMap<u32, script::QuestState>,
    actor: Record,
    player: Record,
    stats: usize,
}
fn quest(b: &[u8], flags: u32) -> Option<script::QuestState> {
    let mut r = Reader { b, p: 0 };
    let status = if flags & 2 != 0 { r.field(1).ok()? } else { 0 };
    let mut q = script::QuestState::default();
    q.running = status & 1 != 0;
    q.completed = status & 2 != 0;
    q.delay = 5.0;
    if flags & 0x80000000 != 0 {
        for _ in 0..r.count().ok()? {
            let stage = r.field(1).ok()? as u16;
            let done = r.field(1).ok()?;
            if done > 1 {
                return None;
            }
            for _ in 0..r.count().ok()? {
                r.field(1).ok()?;
                if r.field(1).ok()? != 0 {
                    r.field(4).ok()?;
                }
            }
            if done != 0 {
                q.stages_done.insert(stage);
                q.stage = q.stage.max(stage);
            }
        }
    }
    if flags & 0x40000000 != 0 {
        for _ in 0..r.count().ok()? {
            r.field(4).ok()?;
            r.take(8).ok()?;
            r.bar().ok()?;
        }
        r.field(1).ok()?;
        r.field(1).ok()?;
    }
    if flags & 0x20000000 != 0 {
        for _ in 0..r.count().ok()? {
            let id = r.field(4).ok()? as i32;
            let bits = r.field(4).ok()?;
            if bits & 1 != 0 {
                q.objectives_displayed.insert(id);
            }
            if bits & 2 != 0 {
                q.objectives_completed.insert(id);
            }
        }
    }
    (r.p == b.len()).then_some(q)
}

/// Le rang prêté à un plugin que nous ne connaissons pas : aucun de nos objets ne le porte.
const STRANGER: u32 = 0xfe;

/// Un FormID de la partie, avec le rang que son plugin porte chez nous. Elle numérote ses plugins
/// dans l'ordre où le joueur les chargeait ; `0xFF` désigne ce qui est né en cours de partie.
fn to_ours(plugins: &[u32], id: u32) -> u32 {
    let rank = match id >> 24 {
        0xff => 0xff,
        file => plugins.get(file as usize).copied().unwrap_or(STRANGER),
    };
    rank << 24 | id & 0xff_ffff
}

/// L'inverse, ou `None` si la partie ne charge pas ce plugin.
fn to_theirs(plugins: &[u32], id: u32) -> Option<u32> {
    let file = plugins.iter().position(|&rank| rank == id >> 24 && rank != STRANGER)?;
    Some((file as u32) << 24 | id & 0xff_ffff)
}

fn layout(b: &[u8]) -> Result<Layout> {
    let h = header(b)?;
    let mut r = Reader { b, p: h.image.end };
    r.byte()?;
    let n = r.num(4)? as usize;
    let table = r.p + n;
    let count = r.field(1)?;
    if count == 0 || !r.text()?.eq_ignore_ascii_case("falloutnv.esm") {
        return Err("FalloutNV.esm absent".into());
    }
    let mut plugins = vec![0];
    for _ in 1..count {
        plugins.push(official_rank(&r.text()?).map_or(STRANGER, u32::from));
    }
    if r.p != table {
        return Err("taille de liste de plugins invalide".into());
    }
    let mut a = [0usize; 8];
    for slot in &mut a {
        *slot = r.num(4)? as usize;
    }
    let [refs, footer, g1, forms, g3, ng, ng3, nf] = a;
    if !(r.p <= g1 && g1 < forms && forms < g3 && g3 <= refs && refs < footer && footer <= b.len())
        || ng > 256
        || ng3 > 256
        || nf > (g3 - forms) / 10
    {
        return Err("table de sections FOS invalide".into());
    }
    r.p = footer;
    let tail_size = r.num(4)? as usize;
    r.take(tail_size)?;
    if r.p != b.len() {
        return Err("taille de fin de fichier FOS invalide".into());
    }
    r.p = refs;
    let n = r.num(4)? as usize;
    if n > LIMIT || r.p + n * 4 > footer {
        return Err("table de FormID invalide".into());
    }
    let ids = r
        .take(n * 4)?
        .chunks_exact(4)
        .map(|v| to_ours(&plugins, u32::from_le_bytes(v.try_into().unwrap())))
        .collect::<Vec<_>>();
    let mut location = None;
    let mut globals = HashMap::new();
    r.p = g1;
    for _ in 0..ng {
        let ty = r.num(4)?;
        let n = r.num(4)? as usize;
        let at = r.p;
        let mut block = Reader {
            b: r.take(n)?,
            p: 0,
        };
        match ty {
            1 if n >= 36 && block.b[22] == b'|' && block.b[35] == b'|' => location = Some(at),
            3 => {
                for _ in 0..block.count()? {
                    let id = block.reference(&ids)?;
                    block.bar()?;
                    globals.insert(id, at + block.p);
                    block.field(4)?;
                }
            }
            _ => {}
        }
    }
    if r.p != forms {
        return Err("fin des données globales incohérente".into());
    }
    let mut actor = None;
    let mut player = None;
    let mut quests = HashMap::new();
    for _ in 0..nf {
        let id = r.reference(&ids)?;
        let flags = r.num(4)?;
        let ty = r.byte()?;
        r.byte()?;
        let len_at = r.p;
        let size = r.num([1, 2, 4, 4][(ty >> 6) as usize])? as usize;
        let data = r.p;
        let slice = r.take(size)?;
        let rec = Record {
            len_at,
            data,
            end: r.p,
            flags,
        };
        match (id, ty & 63) {
            (7, 10) => actor = Some(rec),
            (0x14, 1) => player = Some(rec),
            (_, 9) if id >> 24 < STRANGER => {
                if let Some(q) = quest(slice, flags) {
                    quests.insert(id, q);
                }
            }
            _ => {}
        }
    }
    if r.p != g3 {
        return Err("fin des changements FOS incohérente".into());
    }
    for _ in 0..ng3 {
        r.num(4)?;
        let n = r.num(4)? as usize;
        r.take(n)?;
    }
    if r.p != refs {
        return Err("fin de table globale invalide".into());
    }
    let actor = actor.ok_or("fiche joueur FOS absente")?;
    let player = player.ok_or("position joueur FOS absente")?;
    let location = location.ok_or("localisation FOS absente")?;
    let d = player.data;
    if player.flags & 2 == 0
        || player.end - d < 28
        || b[d + 27] != b'|'
        || b[d..d + 3] != b[location + 19..location + 22]
        || b[d + 3..d + 15] != b[location + 23..location + 35]
    {
        return Err("positions FOS contradictoires".into());
    }
    let pattern = string(&h.info.name)?;
    let stats = b[actor.data..actor.end]
        .windows(pattern.len())
        .position(|v| v == pattern)
        .and_then(|i| i.checked_sub(8))
        .map(|i| i + actor.data)
        .ok_or("nom absent de la fiche joueur")?;
    if b[stats + 7] != b'|' || !b[stats..stats + 7].iter().all(|n| (1..=10).contains(n)) {
        return Err("S.P.E.C.I.A.L. invalide".into());
    }
    Ok(Layout {
        h,
        table,
        offsets: [refs, footer, g1, forms, g3],
        ids,
        plugins,
        location,
        globals,
        quests,
        actor,
        player,
        stats,
    })
}

struct Inventory {
    span: Range<usize>,
    stacks: Vec<(u32, i32, Range<usize>)>,
}
fn inventory(b: &[u8], l: &Layout) -> Result<Inventory> {
    let d = l.player.data;
    let mut r = Reader {
        b: &b[..l.player.end],
        p: d + 28,
    };
    for _ in 0..232 {
        r.field(4)?;
    }
    r.field(1)?;
    r.field(4)?;
    for _ in 0..r.count()? {
        match r.field(1)? {
            0x5e => {
                for _ in 0..r.count()? {
                    r.take(3)?;
                    r.bar()?;
                    r.field(1)?;
                }
            }
            0x18 => {
                r.take(3)?;
                r.bar()?;
                r.take(12)?;
                r.bar()?;
                r.field(4)?;
            }
            0x74 => {
                r.take(3)?;
                r.bar()?;
            }
            0x60 => {
                r.field(4)?;
            }
            0x1d => {
                for _ in 0..r.count()? {
                    r.field(3)?;
                }
            }
            0x75 => {
                r.field(3)?;
                r.field(3)?;
                r.field(1)?;
            }
            t => return Err(format!("extension de joueur FOS non reconnue ({t:02x})")),
        }
    }
    let start = r.p;
    let mut stacks = vec![];
    for _ in 0..r.count()? {
        let at = r.p;
        let id = r.reference(&l.ids)?;
        r.bar()?;
        let count = r.field(4)? as i32;
        for _ in 0..r.count()? {
            for _ in 0..r.count()? {
                match r.field(1)? {
                    0x16 | 0x6e => {}
                    0x24 => {
                        r.field(2)?;
                    }
                    0x21 | 0x1c => {
                        r.field(3)?;
                    }
                    0x25 | 0x30 => {
                        r.field(4)?;
                    }
                    0x0d => {
                        r.field(3)?;
                        for _ in 0..r.count()? {
                            r.field(4)?;
                            r.take(8)?;
                            r.bar()?;
                        }
                        r.field(1)?;
                        r.field(1)?;
                    }
                    t => return Err(format!("extension d'objet FOS non reconnue ({t:02x})")),
                }
            }
        }
        stacks.push((id, count, at..r.p));
    }
    Ok(Inventory {
        span: start..r.p,
        stacks,
    })
}

pub(super) fn read(b: &[u8], esm: &EsmContents) -> Result<State> {
    let l = layout(b)?;
    let d = l.player.data;
    let place = Reader { b, p: d }.reference(&l.ids)?;
    let world = Reader {
        b,
        p: l.location + 5,
    }
    .reference(&l.ids)?;
    if place == 0 || place >> 24 != 0 || place == world && place != MOJAVE {
        return Err(format!("zone FOS non gérée : {place:08X}"));
    }
    let mut machine = script::MachineSave::default();
    for (name, id) in &esm.forms_by_name {
        if let Some(&at) = l.globals.get(id) {
            machine.globals.insert(name.clone(), float(b, at)?);
        }
    }
    let hour = float(b, *l.globals.get(&0x38).ok_or("heure absente")?)?;
    let days = float(b, *l.globals.get(&0x39).ok_or("jour absent")?)?;
    let bag = inventory(b, &l)?;
    for (id, count, _) in bag.stacks {
        if count > 0 {
            let held = machine.player.inventory.entry(id).or_default();
            *held = held
                .checked_add(count)
                .ok_or("inventaire FOS hors limites")?;
        }
    }
    machine.player.karma = float(b, d + 28 + 100 * 5)?.round() as i32;
    machine.player.xp = float(b, d + 28 + 101 * 5)?.round() as i32;
    let special = b[l.stats..l.stats + 7].try_into().unwrap();
    machine.quests = l.quests;
    let info = l.h.info;
    let character = Character::from_stats(esm, info.name, info.level, special);
    let elapsed = info
        .time
        .split('.')
        .try_fold(0u64, |acc, v| {
            acc.checked_mul(60)?.checked_add(v.parse().ok()?)
        })
        .unwrap_or(0);
    let state = State {
        character,
        machine,
        dialogue: None,
        speaker_seat: None,
        elapsed,
        notices: Default::default(),
        location: info.location,
        cell: if place == MOJAVE { 0 } else { place },
        creation: None,
        feet: [float(b, d + 3)?, float(b, d + 7)?, float(b, d + 11)?],
        outdoor: None,
        yaw: 90.0 - float(b, d + 23)?.to_degrees(),
        pitch: -float(b, d + 15)?.to_degrees(),
        god: false,
        sneaking: false,
        greeted: Default::default(),
        day: days.floor() as u32,
        hour,
        resident_seats: Default::default(),
        hidden: Default::default(),
        seat: None,
        radio: None,
        markers: None,
        visited: None,
        vertical: 0.,
        grounded: false,
        question: None,
        in_bed: false,
        bed_pose: (0, 0, 0.0),
        name_entry: None,
        center: None,
        world: "WastelandNV".into(),
        esm: "FalloutNV.esm".into(),
        choice: None,
    };
    state.validate()?;
    Ok(state)
}

fn ref_bytes(ids: &mut Vec<u32>, plugins: &[u32], id: u32) -> Result<[u8; 3]> {
    let index = match ids.iter().position(|&i| i == id) {
        Some(i) => i + 1,
        None if id != 0 && to_theirs(plugins, id).is_some() && ids.len() < LIMIT => {
            ids.push(id);
            ids.len()
        }
        _ => return Err(format!("FormID non exportable : {id:08X}")),
    };
    Ok([(index >> 16) as u8, (index >> 8) as u8, index as u8])
}

fn sized(n: usize, width: usize) -> Result<Vec<u8>> {
    if n as u64 >= 1u64 << (width * 8) {
        return Err("enregistrement FOS trop grand".into());
    }
    Ok((n as u32).to_le_bytes()[..width].to_vec())
}
fn encode_count(n: usize) -> Result<Vec<u8>> {
    let tag = if n < 64 {
        0
    } else if n < 16384 {
        1
    } else {
        2
    };
    let mut v = sized(n * 4 + tag, 1 << tag)?;
    v.push(b'|');
    Ok(v)
}

// On change uniquement les quantités. Chaque pile d'origine garde ses propriétés
// (usure, équipements, mods). Une nouvelle pile simple a zéro liste de propriétés.
fn update_bag(
    b: &[u8],
    bag: &Inventory,
    ids: &mut Vec<u32>,
    plugins: &[u32],
    state: &State,
    merge: bool,
) -> Result<Vec<u8>> {
    let mut wanted = state.machine.player.inventory.clone();
    let mut existing = HashMap::<u32, i32>::new();
    for (id, count, _) in &bag.stacks {
        let total = existing.entry(*id).or_default();
        *total = total
            .checked_add((*count).max(0))
            .ok_or("quantité FOS invalide")?;
    }
    let mut n = 0;
    let mut bytes = Vec::new();
    for (id, count, range) in &bag.stacks {
        let mut stack = b[range.clone()].to_vec();
        if *count > 0 {
            if let Some(left) = wanted.get_mut(id) {
                // Seule une pile sans propriétés peut absorber les objets supplémentaires.
                let remaining = existing.get_mut(id).unwrap();
                let extra = if range.len() == 11 {
                    (*left - *remaining).max(0)
                } else {
                    0
                };
                *remaining -= *count;
                let take = (*left).min(*count) + extra;
                *left -= take;
                if take <= 0 {
                    continue;
                }
                put(&mut stack, 4, take as u32);
            } else if !merge {
                continue;
            }
        }
        bytes.extend(stack);
        n += 1;
    }
    let mut extra: Vec<_> = wanted.into_iter().filter(|(_, count)| *count > 0).collect();
    extra.sort_unstable();
    for (id, count) in extra {
        bytes.extend(ref_bytes(ids, plugins, id)?);
        bytes.push(b'|');
        bytes.extend(count.to_le_bytes());
        bytes.extend(b"|\0|");
        n += 1;
    }
    let mut out = encode_count(n)?;
    out.extend(bytes);
    Ok(out)
}

pub(super) fn export(b: &[u8], s: &State, shot: &image::RgbImage, merge: bool) -> Result<Vec<u8>> {
    s.validate()?;
    if !s.world.eq_ignore_ascii_case("wastelandnv")
        || !s.esm.eq_ignore_ascii_case("falloutnv.esm")
        || s.cell >> 24 != 0
    {
        return Err("export limité aux zones de FalloutNV.esm".into());
    }
    let mut l = layout(b)?;
    let bag = inventory(b, &l)?;
    let old_len = l.ids.len();
    let g = l.location;
    let d = l.player.data;
    let mut out = b.to_vec();
    let place = ref_bytes(&mut l.ids, &l.plugins, if s.cell == 0 { MOJAVE } else { s.cell })?;
    if s.cell == 0 || place != b[d..d + 3] {
        out[g + 5..g + 8].copy_from_slice(&ref_bytes(&mut l.ids, &l.plugins, MOJAVE)?);
    }
    out[g + 19..g + 22].copy_from_slice(&place);
    out[d..d + 3].copy_from_slice(&place);
    for (i, &f) in s.feet.iter().enumerate() {
        put(&mut out, d + 3 + i * 4, f.to_bits());
        put(&mut out, g + 23 + i * 4, f.to_bits());
        if i < 2 {
            put(&mut out, g + 9 + 5 * i, (f / 4096.).floor() as i32 as u32);
        }
    }
    put(&mut out, d + 15, (-s.pitch.to_radians()).to_bits());
    put(
        &mut out,
        d + 23,
        (90. - s.yaw).rem_euclid(360.).to_radians().to_bits(),
    );
    for (id, value) in [(0x38, s.hour), (0x39, s.day as f32 + s.hour / 24.)] {
        put(
            &mut out,
            *l.globals.get(&id).ok_or("horloge introuvable")?,
            value.to_bits(),
        );
    }
    for (slot, value) in [(100, s.machine.player.karma), (101, s.machine.player.xp)] {
        let at = d + 28 + 5 * slot;
        if float(b, at)?.round() as i32 != value {
            put(&mut out, at, (value as f32).to_bits());
        }
    }
    out[l.stats..l.stats + 7].copy_from_slice(&s.character.special);
    let mut head = out[..100].to_vec();
    let name = string(&s.character.name)?;
    head.extend(&name);
    head.extend(string(&l.h.title)?);
    head.extend(s.character.level.to_le_bytes());
    head.push(b'|');
    head.extend(string(&s.location)?);
    head.extend(string(&s.time())?);
    let size = head.len() - 15;
    put(&mut head, 11, size as u32);
    put(&mut head, 95, l.h.number.saturating_add(1));
    let (w, h) = l.h.size;
    let pixels = image::imageops::resize(shot, w, h, image::imageops::FilterType::Triangle);
    out[l.h.image.clone()].copy_from_slice(&pixels);
    let mut edits = vec![(0..l.h.image.start, head)];
    let name_start = l.stats + 8;
    let name_end = name_start + string(&l.h.info.name)?.len();
    let stacks = update_bag(b, &bag, &mut l.ids, &l.plugins, s, merge)?;
    for (rec, span, replacement) in [
        (l.actor, name_start..name_end, name),
        (l.player, bag.span, stacks),
    ] {
        let n = rec.end - rec.data - span.len() + replacement.len();
        edits.push((rec.len_at..rec.data, sized(n, rec.data - rec.len_at)?));
        edits.push((span, replacement));
    }
    let refs = l.offsets[0];
    put(&mut out, refs, l.ids.len() as u32);
    let end = refs + 4 + 4 * old_len;
    edits.push((
        end..end,
        l.ids[old_len..]
            .iter()
            .flat_map(|&x| to_theirs(&l.plugins, x).unwrap_or(x).to_le_bytes())
            .collect(),
    ));
    // Tous les offsets de la FLT sont absolus, même si seule la longueur du nom change.
    for (i, offset) in l.offsets.into_iter().enumerate() {
        let mut shifted = offset;
        for (range, repl) in &edits {
            if range.end <= offset {
                shifted = shifted - range.len() + repl.len();
            }
        }
        put(&mut out, l.table + 4 * i, shifted as u32);
    }
    edits.sort_by_key(|(range, _)| range.start);
    let mut result = Vec::with_capacity(out.len() + 1024);
    let mut cursor = 0;
    for (span, v) in edits {
        result.extend_from_slice(
            out.get(cursor..span.start)
                .ok_or("sections FOS superposées")?,
        );
        result.extend(v);
        cursor = span.end;
    }
    result.extend_from_slice(&out[cursor..]);
    let check = read(&result, &EsmContents::default())?;
    if check.feet != s.feet
        || check.cell != s.cell
        || check.character.name != s.character.name
        || check.character.special != s.character.special
        || (!merge && check.machine.player.inventory != s.machine.player.inventory)
    {
        return Err("échec de relecture de l'export FOS".into());
    }
    Ok(result)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    // Petit fichier structurel sans données du jeu. Les tailles, les offsets et les
    // références sont construits indépendamment du code qui déplace les sections.
    pub(in crate::saves) fn fixture() -> Vec<u8> {
        fn field(b: &mut Vec<u8>, value: u32) {
            b.extend(value.to_le_bytes());
            b.push(b'|');
        }
        let mut b = MAGIC.to_vec();
        b.extend([0; 4]);
        field(&mut b, 48);
        b.extend([0; 64]);
        b.push(b'|');
        for n in [1, 1, 5] {
            field(&mut b, n);
        }
        b.extend(b"\x01\0|A|\0\0||");
        field(&mut b, 1);
        b.extend(b"\x01\0|X|\x09\0|001.02.03|");
        let header_size = b.len() as u32 - 15;
        put(&mut b, 11, header_size);
        b.extend([0, 0, 0, 0x1b]);
        b.extend(19u32.to_le_bytes());
        b.extend(b"\x01|\x0d\0|FalloutNV.esm|");
        let table = b.len();
        b.extend([0; 100]);
        let globals = b.len();
        b.extend(1u32.to_le_bytes());
        b.extend(36u32.to_le_bytes());
        field(&mut b, 0);
        b.extend(b"\0\0\x01|");
        field(&mut b, 0);
        field(&mut b, 0);
        b.extend(b"\0\0\x01|");
        b.extend([0; 12]);
        b.push(b'|');
        b.extend(3u32.to_le_bytes());
        b.extend(20u32.to_le_bytes());
        b.extend(b"\x08|\0\0\x02|");
        field(&mut b, 12f32.to_bits());
        b.extend(b"\0\0\x03|");
        field(&mut b, 1.5f32.to_bits());
        let forms = b.len();
        b.extend(b"\0\0\x04\0\0\0\0\x0a\x01\x0d");
        b.extend([5; 7]);
        b.extend(b"|\x01\0|A|");
        b.extend(b"\0\0\x05\x02\0\0\0\x41\x01");
        let size_at = b.len();
        b.extend([0, 0]);
        b.extend([0, 0, 1]);
        b.extend([0; 24]);
        b.push(b'|');
        for _ in 0..232 {
            field(&mut b, 0);
        }
        b.extend(b"\0|");
        field(&mut b, 1f32.to_bits());
        b.extend(b"\0|\0|");
        let size = (b.len() - size_at - 2) as u16;
        b[size_at..size_at + 2].copy_from_slice(&size.to_le_bytes());
        let refs = b.len();
        for n in [5, MOJAVE, 0x38, 0x39, 7, 0x14] {
            b.extend(n.to_le_bytes());
        }
        let footer = b.len();
        b.extend(b"\x05\0\0\0\0\0\0\0|");
        for (i, n) in [refs, footer, globals, forms, refs, 2, 0, 2]
            .into_iter()
            .enumerate()
        {
            put(&mut b, table + i * 4, n as u32);
        }
        b
    }

    /// La partie charge Old World Blues avant Dead Money, et un mod inconnu entre les deux.
    #[test]
    fn form_ids_follow_the_plugins_of_the_save() {
        let plugins = ["FalloutNV.esm", "OldWorldBlues.esm", "Mod.esp", "deadmoney.esm"]
            .map(|name| official_rank(name).map_or(STRANGER, u32::from));
        assert_eq!(to_ours(&plugins, 0x0100_c79a), 0x0300_c79a);
        assert_eq!(to_ours(&plugins, 0x0300_0801), 0x0100_0801);
        assert_eq!(to_ours(&plugins, 0x0000_000f), 0xf);
        assert_eq!(to_ours(&plugins, 0xff00_0801), 0xff00_0801);
        assert_eq!(to_ours(&plugins, 0x0200_0801) >> 24, STRANGER);
        assert_eq!(to_theirs(&plugins, 0x0100_0801), Some(0x0300_0801));
        assert_eq!(to_theirs(&plugins, 0x0400_0801), None, "Lonesome Road n'y est pas");
        assert_eq!(to_theirs(&plugins, 0xfe00_0801), None);
    }

    #[test]
    fn moves_sections_and_extends_the_form_id_table() {
        let b = fixture();
        let esm = EsmContents::default();
        let mut s = read(&b, &esm).unwrap();
        assert_eq!(s.elapsed, 3723);
        s.character.name = "André".into();
        s.cell = 0x103df9;
        s.feet = [15., -56., 80.];
        // Passe d'un compteur à un octet à un compteur à deux octets.
        for id in 100..165 {
            s.machine.player.inventory.insert(id, 3);
        }
        let shot = image::RgbImage::new(1, 1);
        let out = export(&b, &s, &shot, false).unwrap();
        let restored = read(&out, &esm).unwrap();
        assert_eq!(restored.cell, s.cell);
        assert_eq!(
            restored.machine.player.inventory,
            s.machine.player.inventory
        );
        assert_eq!(layout(&out).unwrap().ids.len(), 5 + 65 + 1);
        assert!(out.ends_with(&b[b.len() - 9..]));
        for i in 0..b.len() {
            assert!(read(&b[..i], &esm).is_err());
        }
    }
}
