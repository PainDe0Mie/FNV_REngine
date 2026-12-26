//! La pleine taille près du joueur, et de moins en moins à mesure qu'on s'éloigne.
//!
//! Le moteur garde toute la carte chargée, soit plus de cinq mille textures et leurs reliefs. En 2K
//! elles ne tiennent sur aucune carte graphique courante. Toutes en gardent donc une version réduite,
//! et celles qui entourent le joueur reçoivent en plus la leur : entière tout près, puis deux fois
//! plus petite chaque fois que la distance double. À l'écran, elle montre alors autant de points.
//!
//! Un fil lit les fichiers et les envoie à la carte. Le fil de rendu choisit ce qui est proche, borne
//! la mémoire et échange les textures.

use super::{PreparedTexture, Source, TextureManager, coverage, mip_levels, view_of, wgpu_format, write_level};
use crate::formats::dds::DdsImage;
use crate::formats::esm::CELL_SIZE;
use crate::render::DrawGroup;
use crate::vfs::VirtualFileSystem;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Jusqu'où une texture de 2048 points se voit entière. Une de 4096 va deux fois moins loin, une de
/// 1024 deux fois plus.
const REACH: f32 = CELL_SIZE * std::f32::consts::SQRT_2;
/// Textures mises en place par image, au plus. L'envoi est déjà fait, il ne reste qu'à les brancher.
const PER_FRAME: usize = 8;
/// Un décor qui arrive par morceaux ne se reclasse pas à chaque morceau.
const PATIENCE: Duration = Duration::from_millis(400);
/// L'envoi se fait par tranches : la carte se partage avec le fil de rendu, qui attend la fin de chacune.
const SLICE: usize = 512 * 1024;

/// Les images d'une matière : deux seuils de découpe ne corrigent pas les niveaux lointains pareil.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Variant {
    color: String,
    threshold: u8,
    normal: Option<String>,
}

/// Ce que le fil doit préparer, dans l'ordre des envois. Il s'arrête dès que le fil de rendu
/// lâche sa référence.
struct Order {
    source: Weak<VirtualFileSystem>,
    wanted: Vec<Request>,
}

/// La couleur et le relief n'ont pas forcément la même taille. Une vue déjà entière
/// suit la demande de sa voisine sans être relue ni envoyée à nouveau.
struct Request {
    variant: Variant,
    side: u32,
    color: Option<wgpu::TextureView>,
    normal: Option<wgpu::TextureView>,
}

struct Sharp {
    variant: Variant,
    side: u32,
    color: wgpu::TextureView,
    normal: Option<wgpu::TextureView>,
    cost: usize,
}

enum Ready {
    Install(Sharp),
    /// Tout ce que l'ordre demandait est en place, ou ne peut pas l'être.
    Done(Weak<Order>),
}

/// Une texture en place, et les matières qui la portent.
struct Resident {
    sharp: Sharp,
    /// Par nom de matière : la version réduite, qu'on remettra, et sa remplaçante.
    bindings: HashMap<String, (Arc<wgpu::BindGroup>, Arc<wgpu::BindGroup>)>,
}

struct Link {
    orders: Sender<Arc<Order>>,
    ready: Receiver<Ready>,
}

#[derive(Default)]
pub(in crate::render) struct Loader {
    /// Matières par couple couleur/relief, pour ne pas parcourir tout le décor à chaque envoi.
    names: HashMap<Variant, Vec<String>>,
    live: HashMap<Variant, Resident>,
    /// La remplaçante de chaque version réduite, par son adresse, et l'inverse.
    shown: HashMap<usize, Arc<wgpu::BindGroup>>,
    originals: HashMap<usize, Arc<wgpu::BindGroup>>,
    wanted: HashMap<Variant, u32>,
    place: Option<(u16, [i32; 3])>,
    dirty: bool,
    ranked: Option<Instant>,
    /// Relevé des vues du décor entre deux chargements.
    footprint: Option<(u64, usize, u64)>,
    order: Option<Arc<Order>>,
    link: Option<Link>,
}

/// Distance à l’instance la plus proche. À distance nulle, une sphère
/// qui englobe la caméra passe avant un simple point.
#[derive(Clone, Copy)]
struct Proximity {
    distance: f32,
    inside: bool,
}

impl Proximity {
    const FAR: Self = Self { distance: f32::INFINITY, inside: false };

    fn include(&mut self, gap: f32, eye: [f32; 3], spheres: &[([f32; 3], f32)]) {
        // La sphère de la grappe peut englober la caméra entre deux rochers
        // lointains. Sa distance ne sert qu’à écarter une grappe déjà trop loin.
        if self.inside || gap > self.distance {
            return;
        }
        for &(center, radius) in spheres {
            let d2 = crate::render::distance2(center, eye);
            if radius > 0. && d2 <= radius * radius {
                self.distance = 0.;
                self.inside = true;
                break;
            }
            self.distance = self.distance.min((d2.sqrt() - radius).max(0.));
        }
    }

    fn compare(self, other: Self) -> std::cmp::Ordering {
        self.distance.total_cmp(&other.distance).then_with(|| other.inside.cmp(&self.inside))
    }
}

/// Une matière et sa distance, avec la taille de ses fichiers.
struct Seen {
    distance: f32,
    variant: Variant,
    files: [Option<Source>; 2],
}

impl Seen {
    /// Une image déjà entière ne coûte plus rien au voisinage.
    fn reduced(&self) -> impl Iterator<Item = &Source> {
        self.files.iter().flatten().filter(|file| file.held < file.side)
    }

    /// Ce que la matière ajoute quand aucun côté ne dépasse `side`.
    fn cost(&self, side: u32) -> usize {
        let one = |file: &Source| {
            let mut bytes = file.bytes;
            let mut at = file.side;
            while at > side {
                (at, bytes) = (at / 2, bytes / 4);
            }
            bytes
        };
        self.reduced().map(one).sum()
    }

    /// Le côté utile à cette distance, s'il dépasse celui que la matière garde partout.
    fn ideal(&self, side: u32, base: u32) -> Option<u32> {
        let whole = self.reduced().map(|file| file.side).max()?;
        let mut useful = side;
        while useful > base && self.distance > REACH * 2048. / useful as f32 {
            useful /= 2;
        }
        // Une petite image est déjà entière avant : la redemander plus grande ne donnerait rien.
        while useful > base && useful / 2 >= whole {
            useful /= 2;
        }
        (useful > base).then_some(useful)
    }
}

/// Ce qui reste en place, et ce qu'on demande avec son côté. La place va d'abord au plus proche, et ce
/// qui n'en trouve pas prend une taille au-dessous. Une texture plus fine que nécessaire reste tant
/// qu'elle ne gêne personne : revenir sur ses pas ne relit rien.
fn share(seen: &[Seen], live: impl Fn(&Variant) -> Option<(u32, usize)>, side: u32, base: u32, memory: usize) -> (HashSet<Variant>, Vec<(Variant, u32)>) {
    let (mut kept, mut asked, mut extra) = (HashSet::new(), Vec::new(), Vec::new());
    let mut left = memory;
    for one in seen {
        let have = live(&one.variant);
        let mut wish = one.ideal(side, base).unwrap_or(base);
        // Même en rapetissant, une texture doit encore tenir après celles qui la précèdent.
        // La version de base est déjà payée, et sert de dernier recours.
        let needed = loop {
            if wish <= base {
                break 0;
            }
            let held = have.filter(|&(at, _)| at == wish);
            let cost = held.map_or_else(|| one.cost(wish), |(_, cost)| cost);
            if cost <= left {
                left -= cost;
                break cost;
            }
            wish /= 2;
        };
        if let Some((at, cost)) = have && at > wish {
            // N'accorder le surplus qu'après avoir servi toute la liste.
            extra.push((one, wish, cost.saturating_sub(needed)));
        } else if wish > base {
            if have.is_some() {
                kept.insert(one.variant.clone());
            }
            if have.is_none_or(|(at, _)| at != wish) {
                asked.push((one.variant.clone(), wish));
            }
        }
    }
    let upgrades = asked.len();
    for (one, wish, cost) in extra {
        if cost <= left {
            left -= cost;
            kept.insert(one.variant.clone());
        } else if wish > base {
            // L'ancienne reste visible en attendant la nouvelle.
            kept.insert(one.variant.clone());
            asked.push((one.variant.clone(), wish));
        }
    }
    // Libérer la place avant de l'employer : au croisement de deux murs, on ne veut
    // pas leurs deux grandes versions en même temps. Chaque lot reste trié par distance.
    asked.rotate_left(upgrades);
    (kept, asked)
}

fn address(group: &Arc<wgpu::BindGroup>) -> usize {
    Arc::as_ptr(group) as usize
}

impl Loader {
    pub(super) fn offer(&mut self, key: &str) {
        let material = super::MaterialKey::parse(key);
        let color = material.diffuse;
        if !color.contains(':') && !super::is_interface(color) && !super::is_distant(color) {
            let (color, normal) = (color.to_owned(), material.normal.map(str::to_owned));
            let names = self.names.entry(Variant { color, threshold: material.threshold, normal }).or_default();
            if !names.iter().any(|name| name == key) {
                names.push(key.to_owned());
            }
            self.dirty = true;
        }
    }

    /// Un nouveau lot peut reprendre une texture déjà chargée, sans nouvel envoi.
    pub(in crate::render) fn groups_changed(&mut self) {
        self.dirty = true;
    }

    /// Ce que cette matière montre en ce moment.
    pub(in crate::render) fn shown(&self, group: Arc<wgpu::BindGroup>) -> Arc<wgpu::BindGroup> {
        self.shown.get(&address(&group)).cloned().unwrap_or(group)
    }

    /// Oublie tout ce qui vient des textures en place, qui vont être relues.
    pub(super) fn clear(&mut self) {
        // Un nouveau pack peut redonner le même nom et la même taille à une autre image.
        // Fermer aussi la file des réponses, y compris celles déjà en route.
        self.link = None;
        self.names.clear();
        self.forget_footprint();
        self.forget();
    }

    pub(super) fn forget_footprint(&mut self) {
        self.footprint = None;
    }

    fn forget(&mut self) {
        self.live.clear();
        self.shown.clear();
        self.originals.clear();
        self.finish();
        self.place = None;
        self.dirty = true;
    }

    /// Les images encore sans réponse sont illisibles ou n'arriveront plus.
    fn finish(&mut self) {
        self.order = None;
        self.wanted.clear();
    }

    pub(in crate::render) fn restore(&self, groups: &mut [DrawGroup]) {
        for g in groups {
            if let Some(old) = self.originals.get(&address(&g.texture)) {
                g.texture = old.clone();
            }
        }
    }

    /// Combien de textures sont en place, et combien le seront.
    pub(super) fn progress(&self) -> (usize, usize) {
        // La taille précédente reste visible pendant l'échange, mais la nouvelle n'est pas prête.
        let changing = self.wanted.keys().filter(|v| self.live.contains_key(*v)).count();
        let ready = self.live.len() - changing;
        (ready, ready + self.wanted.len())
    }

    /// Redirige chaque lot vers ce que sa matière montre désormais.
    fn dress(&mut self, groups: &mut [DrawGroup]) {
        let bindings = || self.live.values().flat_map(|r| r.bindings.values());
        let shown: HashMap<_, _> = bindings().map(|(old, new)| (address(old), new.clone())).collect();
        let originals = bindings().map(|(old, new)| (address(new), old.clone())).collect();
        for g in groups {
            let worn = address(&g.texture);
            let old = self.originals.get(&worn);
            let new = shown.get(&old.map_or(worn, address)).or(old);
            if let Some(new) = new.filter(|new| address(new) != worn) {
                g.texture = new.clone();
            }
        }
        (self.shown, self.originals) = (shown, originals);
    }

    /// Au plus près de l'œil, pour chaque version réduite encore dessinée ici.
    fn distances(&self, groups: &[DrawGroup], eye: [f32; 3], here: u16) -> HashMap<usize, Proximity> {
        let mut near = HashMap::new();
        for g in groups.iter().filter(|g| g.location == here && g.active > 0) {
            let worn = address(&g.texture);
            let near = near.entry(self.originals.get(&worn).map_or(worn, address)).or_insert(Proximity::FAR);
            for c in &g.clusters {
                if near.inside {
                    break;
                }
                // Les emplacements libres gardent parfois leur dernière sphère.
                let end = c.range.end.min(g.active);
                if c.range.start >= end {
                    continue;
                }
                let gap = if c.range.len() == 1 { 0. } else { crate::render::distance2(c.center, eye).sqrt() - c.radius };
                near.include(gap, eye, &g.instance_spheres[c.range.start..end]);
            }
            if g.clusters.is_empty() {
                for sphere in g.instance_spheres.iter().take(g.active).filter(|s| s.1 > 0.0) {
                    near.include(0., eye, std::slice::from_ref(sphere));
                }
            }
        }
        near
    }

    fn connect(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, supports_bc: bool) -> bool {
        if self.link.is_some() {
            return true;
        }
        let (orders, inbox) = mpsc::channel();
        // Quelques réponses d'avance suffisent, et bornent ce qui attend sur la carte.
        let (reply, ready) = mpsc::sync_channel(PER_FRAME);
        let worker = Worker { device: device.clone(), queue: queue.clone(), supports_bc, inbox, reply };
        if std::thread::Builder::new().name("textures-proches".into()).spawn(move || worker.run()).is_err() {
            eprintln!("[Textures] Fil de lecture indisponible, les textures proches restent réduites.");
            return false;
        }
        self.link = Some(Link { orders, ready });
        true
    }
}

struct Worker {
    device: wgpu::Device,
    queue: wgpu::Queue,
    supports_bc: bool,
    inbox: Receiver<Arc<Order>>,
    reply: SyncSender<Ready>,
}

impl Worker {
    fn run(self) {
        while let Ok(mut order) = self.inbox.recv() {
            // Seul le dernier ordre compte.
            while let Ok(newer) = self.inbox.try_recv() {
                order = newer;
            }
            for request in &order.wanted {
                // Le fil de rendu a changé d'avis quand il ne reste que notre référence.
                if Arc::strong_count(&order) == 1 {
                    break;
                }
                let Some(vfs) = order.source.upgrade() else { break };
                if let Some(sharp) = self.sharpen(&vfs, request)
                    && self.reply.send(Ready::Install(sharp)).is_err()
                {
                    return;
                }
            }
            if Arc::strong_count(&order) > 1 && self.reply.send(Ready::Done(Arc::downgrade(&order))).is_err() {
                return;
            }
        }
    }

    fn sharpen(&self, vfs: &VirtualFileSystem, request: &Request) -> Option<Sharp> {
        let (variant, side) = (&request.variant, request.side);
        let read = |path: &str| match super::prepare(vfs.read_texture(path).ok()?, self.supports_bc)? {
            PreparedTexture::Dds(image) if !image.is_cube() => Some(image),
            _ => None,
        };
        let mut cost = 0;
        let mut send = |path: &str, image: &DdsImage, srgb| {
            let levels = mip_levels(image, path, side)?;
            let view = upload(&self.device, &self.queue, path, image, srgb, side)?;
            cost += levels.filter_map(|i| image.mip(i as usize)).map(|(w, h, _)| image.upload_size(w, h)).sum::<usize>();
            Some(view)
        };
        let color = if let Some(view) = &request.color {
            view.clone()
        } else {
            let mut image = read(&variant.color)?;
            if variant.threshold > 0 && image.has_alpha {
                coverage::correct(&mut image, variant.threshold);
            }
            send(&variant.color, &image, true)?
        };
        let normal = request.normal.clone().or_else(|| {
            let path = variant.normal.as_deref()?;
            send(path, &read(path)?, false)
        });
        // Une carte de relief manquante ne doit pas faire passer la couleur d'origine pour un gain.
        (cost > 0).then(|| Sharp { variant: variant.clone(), side, color, normal, cost })
    }
}

/// Envoie une image à la carte, réduite à `side`. Peut se faire de n'importe quel fil.
pub(super) fn upload(device: &wgpu::Device, queue: &wgpu::Queue, key: &str, image: &DdsImage, srgb: bool, side: u32) -> Option<wgpu::TextureView> {
    let levels = mip_levels(image, key, side)?;
    let (width, height, _) = image.mip(levels.start as usize)?;
    if image.is_cube() || width == 0 || height == 0 || width.max(height) > device.limits().max_texture_dimension_2d {
        return None;
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(key),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format(image.upload_format(), srgb),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (target, source) in levels.enumerate() {
        let (w, h, data) = image.mip(source as usize)?;
        let (row, rows) = (image.format.bytes_per_row(w) as usize, image.format.rows(h));
        // Quatre lignes de points par rangée de blocs.
        let tall = if image.format.is_block_compressed() { 4 } else { 1 };
        let size = if image.upload_format() == image.format { row } else { image.upload_size(w, tall) };
        let step = (SLICE / size.max(1)).max(1) as u32;
        for from in (0..rows).step_by(step as usize) {
            let (top, bottom) = (from * tall, ((from + step) * tall).min(h));
            let bytes = data.get(from as usize * row..((from + step).min(rows)) as usize * row)?;
            let bytes = super::transfer(image, w, bottom - top, bytes);
            write_level(queue, &texture, [0, target as u32, top], w, bottom - top, &bytes, image.upload_format());
        }
    }
    Some(view_of(&texture, false))
}

/// Une chute ou un vol vertical peut rapprocher la caméra du sol
/// sans changer sa position sur la carte.
fn sector(eye: [f32; 3]) -> [i32; 3] {
    eye.map(|v| (v / (CELL_SIZE / 4.)).floor() as i32)
}

impl TextureManager {
    /// Une tenue ou une arme peut encore porter sa version entière, distincte de celle du
    /// décor. Garder sa clé comme pour les autres remplacements, jamais l'ancienne vue.
    pub(super) fn retire_whole(&mut self) {
        self.renewed.retain(|_, (old, _)| old.strong_count() > 0);
        self.worn.clear();
        for (key, old) in self.whole.drain() {
            if Arc::strong_count(&old) > 1 {
                self.near.offer(&key);
                self.renewed.insert(address(&old), (Arc::downgrade(&old), key));
            }
        }
    }

    /// Rattacher aussi les pièces déjà en place. Les suivantes passent par fill_cast_slot.
    pub(in crate::render) fn rebind_parts(&self, groups: &mut [DrawGroup]) {
        if !self.renewed.is_empty() {
            for group in groups {
                if let Some(current) = self.current(&group.texture) {
                    group.texture = self.near.shown(current);
                }
            }
        }
    }

    /// Avance les textures proches d'une image. `wait` : les captures et les mesures attendent que tout
    /// soit en place, une minute au plus.
    pub(in crate::render) fn poll_near(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, groups: &mut [DrawGroup], eye: [f32; 3], here: u16, wait: bool,
    ) {
        if self.stale() {
            return;
        }
        if self.side != self.next_side {
            // Un choix plus petit s'applique à tout de suite ; un plus grand complète ce qui est là.
            if self.next_side < self.side {
                self.near.restore(groups);
                self.near.forget();
                if self.next_side == self.base {
                    // Plus personne ne videra la file. Libérer les vues et réveiller le lecteur.
                    self.near.link = None;
                }
            }
            (self.side, self.near.dirty) = (self.next_side, true);
            if !self.whole.is_empty() {
                self.retire_whole();
                self.rebind_parts(groups);
            }
            self.sweep();
        }
        // Rien à affiner quand toute la scène tient déjà à la taille choisie.
        if self.base >= self.side || !self.near.connect(device, queue, self.supports_bc) {
            return;
        }
        self.rank(device, groups, eye, here, wait);
        if self.near.order.is_none() {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let mut fresh = false;
            let mut replaced = false;
            for _ in 0..PER_FRAME {
                let Some(link) = &self.near.link else { return };
                let answer = match wait {
                    true => link.ready.recv_timeout(Duration::from_millis(1)).map_err(|e| e == RecvTimeoutError::Disconnected),
                    false => link.ready.try_recv().map_err(|e| e == TryRecvError::Disconnected),
                };
                match answer {
                    Ok(Ready::Install(sharp)) => {
                        replaced |= self.near.live.contains_key(&sharp.variant);
                        fresh |= self.install(device, sharp);
                    }
                    Ok(Ready::Done(order)) => {
                        let current = self.near.order.as_ref().is_some_and(|o| std::ptr::eq(order.as_ptr(), Arc::as_ptr(o)));
                        if current {
                            self.near.finish();
                            break;
                        }
                    }
                    Err(false) => break,
                    Err(true) => {
                        // Le fil s'est arrêté. Reprendre au prochain classement.
                        self.near.link = None;
                        self.near.finish();
                        self.near.dirty = true;
                        break;
                    }
                }
            }
            if fresh {
                self.near.dress(groups);
                // Après l'échange seulement, les lots ont lâché les anciennes vues. Un lot
                // de simples ajouts ne justifie pas de parcourir toute la table des rayons.
                if replaced {
                    self.sweep();
                }
            }
            if !wait || self.near.order.is_none() {
                return;
            }
            if Instant::now() > deadline {
                eprintln!("[Textures] Attente des textures proches interrompue, résultat partiel.");
                return;
            }
            let _ = device.poll(wgpu::PollType::Poll);
        }
    }

    /// Un fichier peut fournir plusieurs découpes ou un relief et un masque à des tailles différentes.
    fn background_views(&self) -> impl Iterator<Item = &wgpu::TextureView> {
        self.diffuse_views.values().chain(self.hollow_views.values()).chain(
            [&self.normal_views, &self.mask_views, &self.cube_views, &self.glow_views]
                .into_iter().flat_map(|table| table.values().flatten()),
        )
    }

    /// Pour la commande `textures` seulement. Plafond du décor, nombre de sources DDS
    /// et poids des vues de plus de 1K dans le fond, tenues comprises, hors eau et ciel séparés.
    pub fn cache_detail(&self) -> (u32, usize, u64) {
        let large = self.background_views().chain(self.worn.values())
            .filter(|v| v.texture().width().max(v.texture().height()) > 1024)
            .map(super::view_bytes)
            .sum();
        (self.base, self.sources.len(), large)
    }

    /// Les vues changent au chargement et quand le miroir oublie une couleur,
    /// pas à chaque déplacement du joueur.
    fn background(&mut self) -> u64 {
        // Une tenue peut garder une grande image à côté de celle du décor.
        // Le changement de tenue ne touche pas au compteur des envois de fond.
        let fixed = self.water_bytes + self.sky_bytes + self.worn.values().map(super::view_bytes).sum::<u64>();
        let colors = self.diffuse_views.len();
        if let Some((sent, count, bytes)) = self.near.footprint
            && sent == self.uploaded_bytes && count == colors
        {
            return bytes + fixed;
        }
        let bytes = self.background_views().map(super::view_bytes).sum::<u64>();
        self.near.footprint = Some((self.uploaded_bytes, colors, bytes));
        bytes + fixed
    }

    /// Images en place (fond et détails supplémentaires) et cible, en octets.
    /// Ne mesure ni les envois en cours ni la mémoire réservée par le pilote.
    pub fn cache_bytes(&mut self) -> (u64, u64, u64) {
        let extra = self.near.live.values().map(|r| r.sharp.cost as u64).sum();
        (self.background(), extra, self.memory)
    }

    /// Ce que les textures proches peuvent occuper : la place que les réduites laissent.
    fn room(&mut self) -> usize {
        self.memory.saturating_sub(self.background()).max(self.memory / 8) as usize
    }

    fn request(&self, variant: Variant, side: u32) -> Request {
        let whole = |key: &str| self.sources.get(key).is_some_and(|file| file.held >= file.side);
        let color = if whole(&variant.color) {
            self.diffuse_views.get(&(variant.color.clone(), variant.threshold)).cloned()
        } else {
            None
        };
        let normal = variant.normal.as_deref().filter(|path| whole(path)).and_then(|path| self.normal_views.get(path)?.clone());
        Request { variant, side, color, normal }
    }

    /// Refait la liste des textures voulues quand le joueur se déplace ou que le décor change.
    fn rank(&mut self, device: &wgpu::Device, groups: &mut [DrawGroup], eye: [f32; 3], here: u16, wait: bool) {
        let place = (here, sector(eye));
        let near = &mut self.near;
        let moved = near.place != Some(place);
        let soon = !wait && near.ranked.is_some_and(|at| at.elapsed() < PATIENCE);
        if !(moved || near.dirty) || soon {
            return;
        }
        let Some(source) = self.source.as_ref().map(Arc::downgrade) else { return };
        (near.place, near.dirty, near.ranked) = (Some(place), false, Some(Instant::now()));
        let distances = near.distances(groups, eye, here);
        // Le lointain n'a rien à demander, sauf à garder ce qu'il a déjà.
        let farthest = REACH * 2048. / self.base as f32;
        let mut ranked = Vec::new();
        for (variant, names) in &near.names {
            let closest = names.iter()
                .filter_map(|name| self.cache.get(name))
                .map(|group| distances.get(&address(group)).copied().unwrap_or(Proximity::FAR))
                .min_by(|a, b| a.compare(*b));
            if let Some(p) = closest && (p.distance <= farthest || near.live.contains_key(variant)) {
                ranked.push((variant, p));
            }
        }
        ranked.sort_by(|a, b| a.1.compare(b.1).then_with(|| a.0.cmp(b.0)));
        let seen: Vec<Seen> = ranked
            .into_iter()
            .map(|(variant, near)| {
                let file = |path: &str| self.sources.get(path).copied();
                let files = [file(&variant.color), variant.normal.as_deref().and_then(file)];
                Seen { distance: near.distance, variant: variant.clone(), files }
            })
            .collect();
        let room = self.room();
        let live = |v: &Variant| self.near.live.get(v).map(|r| (r.sharp.side, r.sharp.cost));
        let (kept, asked) = share(&seen, live, self.side, self.base, room);
        self.near.wanted = asked.iter().cloned().collect();
        let wanted = asked.into_iter().map(|(v, side)| self.request(v, side)).collect();
        let order = Arc::new(Order { source, wanted });
        let near = &mut self.near;
        near.live.retain(|variant, _| kept.contains(variant));
        // Remplacer l'ancien ordre l'annule.
        near.order = Some(order.clone());
        if let Some(link) = &near.link {
            let _ = link.orders.send(order);
        }
        // Une matière arrivée après coup reprend la texture déjà en place.
        for variant in kept {
            self.bind_near(device, &variant);
        }
        self.near.dress(groups);
        // En plein air, le joueur peut parcourir toute la carte sans recharger la scène.
        // Les couleurs écartées du voisinage ne doivent pas rester dans la table des rayons.
        self.sweep();
    }

    /// Donne une texture en place à toutes les matières qui la portent.
    fn bind_near(&mut self, device: &wgpu::Device, variant: &Variant) {
        let Some(names) = self.near.names.get(variant) else { return };
        let Some(mut resident) = self.near.live.remove(variant) else { return };
        resident.bindings.retain(|name, (old, _)| self.cache.get(name).is_some_and(|now| Arc::ptr_eq(now, old)));
        for name in names {
            if !resident.bindings.contains_key(name)
                && let Some(old) = self.get(name)
            {
                let new = self.dress(device, name, &resident.sharp.color, resident.sharp.normal.as_ref());
                resident.bindings.insert(name.clone(), (old, new));
            }
        }
        self.near.live.insert(variant.clone(), resident);
    }

    /// Branche une texture prête, si on la veut encore.
    fn install(&mut self, device: &wgpu::Device, sharp: Sharp) -> bool {
        let variant = sharp.variant.clone();
        if self.near.wanted.get(&variant) != Some(&sharp.side) {
            return false;
        }
        self.near.wanted.remove(&variant);
        self.near.live.insert(variant.clone(), Resident { sharp, bindings: HashMap::new() });
        self.bind_near(device, &variant);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    fn variant(name: &str) -> Variant {
        Variant { color: name.into(), threshold: 0, normal: None }
    }

    /// Une image carrée d'un octet par point, sans compter ses petits niveaux.
    fn seen(name: &str, distance: f32, side: u32) -> Seen {
        let file = Source { side, bytes: (side * side) as usize, held: 512 };
        Seen { distance, variant: variant(name), files: [Some(file), None] }
    }

    #[test]
    fn a_vertical_descent_changes_sector_even_at_the_same_map_position() {
        let step = CELL_SIZE / 4.;
        let above = sector([12., -8., step]);
        assert_eq!(above, sector([12., -8., step + 1.]));
        assert_ne!(above, sector([12., -8., step - 1.]));
        assert_ne!(sector([12., -8., 0.]), sector([12., -8., -1.]));
    }

    #[test]
    fn the_scenery_and_its_people_sharpen_but_not_the_interface_nor_the_distance() {
        let offered = |key: &str| {
            let mut loader = Loader::default();
            loader.offer(key);
            loader.names.into_keys().next()
        };
        for key in [r"textures\menus\a.dds", "Fonts/A.dds", "ui:mod.dds", "visage:1.dds", r"textures\landscape\lod\a.dds", r"textures\effects\feu.dds", "Sky/nuage.dds"] {
            assert_eq!(offered(key), None, "{key}");
        }
        let skin = offered(r"textures\characters\ghoul\tete.dds|tete_n.dds").unwrap();
        assert_eq!(skin.normal.as_deref(), Some("tete_n.dds"));
        assert_eq!(offered("feuille.dds|f_n.dds|||128").unwrap().threshold, 128);
    }

    #[test]
    fn materials_with_different_reflections_share_one_request_but_keep_their_names() {
        let mut loader = Loader::default();
        let plain = "vitre.dds|bosses.dds|||63";
        let shiny = "vitre.dds|bosses.dds|reflet.dds|masque.dds|63|lueur.dds";
        for key in [plain, shiny, plain, "vitre.dds|bosses.dds|||95", "vitre.dds|lisse.dds|||63"] {
            loader.offer(key);
        }
        let window = Variant { color: "vitre.dds".into(), normal: Some("bosses.dds".into()), threshold: 63 };
        assert_eq!(loader.names[&window], [plain, shiny]);
        assert_eq!(loader.names.len(), 3);
        loader.clear();
        assert!(loader.names.is_empty());
    }

    #[test]
    fn the_useful_size_halves_when_the_distance_doubles() {
        let at = |distance, whole| seen("mur", distance, whole).ideal(4096, 512);
        let steps = [0.4, 0.9, 1.9, 3.9, 4.1].map(|far| at(far * REACH, 4096));
        assert_eq!(steps, [Some(4096), Some(2048), Some(1024), None, None]);
        assert_eq!(at(0., 1024), Some(1024), "le fichier n'a pas plus");
        assert_eq!((at(0., 512), at(f32::INFINITY, 4096)), (None, None));
        assert_eq!(seen("mur", 0., 4096).ideal(2048, 512), Some(2048), "le choix du joueur borne tout");
        assert_eq!(seen("mur", 0., 2048).cost(512), 512 * 512);
    }

    #[test]
    fn empty_slots_and_spare_instances_do_not_claim_the_nearest_texture() {
        use crate::render::{BlendMode, Layer, meshes};
        let Some((gpu, manager, _)) = loading() else { return };
        let device = &gpu.device;
        let part = || meshes::Piece::own(device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: 4, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false,
        }));
        let texture = manager.default_bind_group();
        let mut group = DrawGroup::blank(part(), part(), 3, 3, texture.clone(), BlendMode::Opaque, Layer::Cutout, 1);
        let eye = [0.; 3];
        let distances = |g: &DrawGroup| manager.near.distances(std::slice::from_ref(g), eye, 1);

        // Le personnage est parti, sa dernière sphère est restée sur place.
        group.instance_spheres[0] = (eye, 1.);
        assert!(distances(&group).is_empty());

        // La grappe a deux places, celle au pied du joueur est libre.
        group.instance_spheres.insert(0, ([30., 0., 0.], 3.));
        group.clusters[0].range = 0..2;
        group.active = 1;
        assert_eq!(distances(&group)[&address(&texture)].distance, 27.);
        group.active = 2;
        assert!(distances(&group)[&address(&texture)].inside);
    }

    #[test]
    fn a_camera_between_two_distant_rocks_does_not_need_their_largest_texture() {
        let eye = [0.; 3];
        let rocks = [([-7200., 0., 0.], 200.), ([7200., 0., 0.], 200.)];
        let mut near = Proximity::FAR;
        near.include(-7500., eye, &rocks);
        assert_eq!(near.distance, 7000.);
        assert_eq!(seen("pierre", near.distance, 2048).ideal(2048, 512), Some(1024));
    }

    #[test]
    fn a_nearer_surface_wins_whatever_the_order_of_the_clusters() {
        let eye = [100., 0., 0.];
        let far = [([200., 0., 0.], 20.), ([0., 0., 0.], 10.)];
        let wall = [([150., 0., 0.], 40.)];
        for reverse in [false, true] {
            let mut near = Proximity::FAR;
            if reverse {
                near.include(-120., eye, &far);
            }
            near.include(-20., eye, &wall);
            near.include(-120., eye, &far);
            assert_eq!(near.distance, 10.);
            assert!(!near.inside);
        }
    }

    #[test]
    fn memory_goes_to_the_nearest_and_the_rest_takes_a_smaller_size() {
        let near = [seen("sol", 0., 2048), seen("mur", 10., 2048), seen("toit", 20., 2048)];
        let none = |_: &Variant| None;
        let (kept, asked) = share(&near, none, 2048, 512, 100 * MIB);
        assert!(kept.is_empty());
        assert_eq!(asked, ["sol", "mur", "toit"].map(|n| (variant(n), 2048)));
        let (_, asked) = share(&near, none, 2048, 512, 6 * MIB);
        assert_eq!(asked, [(variant("sol"), 2048), (variant("mur"), 1024), (variant("toit"), 1024)]);
        let (_, asked) = share(&near, none, 2048, 512, 4 * MIB);
        assert_eq!(asked, [(variant("sol"), 2048)]);
    }

    #[test]
    fn what_is_in_place_stays_until_something_closer_needs_the_room() {
        let two = |v: &Variant| (v.color != "sol").then_some((2048, 4 * MIB));
        let behind = [seen("sol", 0., 2048), seen("mur", 1.5 * REACH, 2048), seen("loin", 9. * REACH, 2048)];
        let (kept, asked) = share(&behind, two, 2048, 512, 12 * MIB);
        assert_eq!(kept, HashSet::from([variant("mur"), variant("loin")]));
        assert_eq!(asked, [(variant("sol"), 2048)]);
        // À l'étroit, le lointain s'en va et le mur prend la taille qui lui suffit.
        let (kept, asked) = share(&behind, two, 2048, 512, 6 * MIB);
        assert_eq!(kept, HashSet::from([variant("mur")]), "visible en attendant");
        assert_eq!(asked, [(variant("mur"), 1024), (variant("sol"), 2048)]);
        // S'approcher demande mieux sans rien effacer.
        let small = |_: &Variant| Some((1024, MIB));
        let (kept, asked) = share(&[seen("mur", 0., 2048)], small, 2048, 512, 12 * MIB);
        assert_eq!((kept.len(), asked), (1, vec![(variant("mur"), 2048)]));
        // Sans place pour mieux, ce qui est là convient, et rien n'est relu.
        let (kept, asked) = share(&[seen("mur", 0., 2048)], small, 2048, 512, 2 * MIB);
        assert_eq!((kept.len(), asked.len()), (1, 0));
    }

    #[test]
    fn shrinking_a_distant_texture_spends_only_what_is_left() {
        // Le mur était près hier. Maintenant le sol prend toute la place.
        let scene = [seen("sol", 0., 2048), seen("mur", 1.5 * REACH, 2048)];
        let old = |v: &Variant| (v.color == "mur").then_some((2048, 4 * MIB));
        let (kept, asked) = share(&scene, old, 2048, 512, 4 * MIB);
        assert_eq!(asked, [(variant("sol"), 2048)]);
        assert!(kept.is_empty());
    }

    #[test]
    fn a_smaller_copy_can_also_take_the_second_best_size() {
        let scene = [seen("sol", 0., 4096), seen("mur", 0.9 * REACH, 4096)];
        let old = |v: &Variant| (v.color == "mur").then_some((4096, 16 * MIB));
        // Le coût idéal serait de 16 + 4 Mio. Il en reste un pour le mur.
        let (kept, asked) = share(&scene, old, 4096, 512, 17 * MIB);
        assert_eq!(asked, [(variant("mur"), 1024), (variant("sol"), 4096)]);
        assert_eq!(kept, HashSet::from([variant("mur")]));
    }

    #[test]
    fn trading_two_sizes_releases_the_old_large_copy_first() {
        let scene = [seen("sol", 0., 2048), seen("mur", 1.5 * REACH, 2048)];
        let old = |v: &Variant| Some(if v.color == "sol" { (1024, MIB) } else { (2048, 4 * MIB) });
        let (kept, asked) = share(&scene, old, 2048, 512, 5 * MIB);
        assert_eq!(kept.len(), 2, "les deux restent visibles en attendant");
        assert_eq!(asked.len(), 2);
        let mut used = 5 * MIB;
        for (variant, side) in asked {
            let one = scene.iter().find(|one| one.variant == variant).unwrap();
            used = used - old(&variant).unwrap().1 + one.cost(side);
            assert!(used <= 5 * MIB, "deux grandes textures en même temps");
        }
        assert_eq!(used, 5 * MIB);
    }

    #[test]
    fn the_budget_counts_each_view_and_only_the_levels_sent() {
        use crate::formats::dds::DdsFormat;
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let room = manager.room();
        manager.base = 4;
        let image = || PreparedTexture::Dds(DdsImage::from_levels(DdsFormat::Rgba8,
            vec![(8, 4, vec![255; 128]), (4, 2, vec![255; 32]), (2, 1, vec![255; 8])], false));
        let insert = |m: &mut TextureManager, key| {
            m.insert_scenery(&device, &queue, key, image(), super::super::Opacity::Solid);
        };
        insert(&mut manager, "herbe.dds||||100");
        assert_eq!(room - manager.room(), 40);
        insert(&mut manager, "herbe.dds||||128");
        assert_eq!(room - manager.room(), 80);
        // Une autre matière utilise la même vue. Aucun envoi de plus.
        insert(&mut manager, "herbe.dds|absent.dds|||128");
        assert_eq!(room - manager.room(), 80);
        let logo = PreparedTexture::Rgba8 { width: 4, height: 2, pixels: vec![255; 32] };
        manager.insert(&device, &queue, "signe.png", logo);
        assert_eq!(room - manager.room(), 112);
        manager.diffuse_views.remove(&("herbe.dds".to_owned(), 100));
        assert_eq!(room - manager.room(), 72);

        // Un mur charge la normale seule. Une autre pièce ajoute les creux,
        // de 16 × 16 jusqu'à 1 × 1, sans nouvel envoi de la normale.
        let rock = PreparedTexture::Dds(DdsImage::from_levels(DdsFormat::Rgba8,
            vec![(16, 16, vec![128; 1024])], false));
        manager.insert_normal(&device, &queue, "pierre_n.dds", Some(&rock), true);
        assert_eq!(room - manager.room(), 72 + 1024);
        manager.insert_hollows(&device, "pierre_n.dds", Some(&rock));
        assert_eq!(room - manager.room(), 72 + 1024 + 341);

        // Même dépense lorsque le terrain est connu dès le départ.
        manager.clear();
        manager.plan_hollows(std::iter::once("pierre.dds|pierre_n.dds|||0||relief"));
        manager.insert_normal(&device, &queue, "pierre_n.dds", Some(&rock), true);
        assert_eq!(room - manager.room(), 1024 + 341);
        manager.clear();
        assert_eq!(manager.room(), room);
    }

    #[test]
    fn the_report_counts_installed_details_and_leaves_the_order_alone() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let key = variant("pierre.dds");
        let image = PreparedTexture::Rgba8 { width: 2, height: 2, pixels: vec![255; 16] };
        manager.insert(&device, &queue, "signe.png", image);
        manager.memory = 256 << 20;
        manager.near.wanted.insert(key.clone(), 2048);
        assert_eq!(manager.cache_bytes(), (16, 0, 256 << 20));
        assert_eq!(manager.progress(), (0, 1));
        let sharp = Sharp { variant: key, side: 2048, color: manager.white.clone(), normal: None, cost: 4 };
        assert!(manager.install(&device, sharp));
        assert_eq!(manager.cache_bytes(), (16, 4, 256 << 20));
        manager.near.forget();
        assert_eq!(manager.cache_bytes(), (16, 0, 256 << 20));
    }

    #[test]
    fn a_normal_map_already_whole_does_not_cut_the_color_budget() {
        let mut wall = seen("mur", 0., 2048);
        wall.variant.normal = Some("mur_n".into());
        wall.files[1] = Some(Source { side: 512, held: 512, bytes: 512 * 512 });
        // Un deuxième exemplaire du relief ferait passer la couleur en 1K.
        let (kept, asked) = share(std::slice::from_ref(&wall), |_| None, 2048, 512, 4 * MIB);
        assert!(kept.is_empty());
        assert_eq!(asked, [(wall.variant, 2048)]);
    }

    #[test]
    fn a_color_without_smaller_levels_only_needs_a_sharper_normal() {
        let mut wall = seen("mur", 0., 2048);
        wall.files[0].as_mut().unwrap().held = 2048;
        assert_eq!(wall.ideal(2048, 512), None);
        wall.files[1] = Some(Source { side: 1024, held: 512, bytes: MIB });
        assert_eq!(wall.ideal(2048, 512), Some(1024));
        assert_eq!(wall.cost(1024), MIB);
    }

    #[test]
    fn only_actual_instances_break_a_tie_at_zero_distance() {
        let eye = [0.; 3];
        let gap = [([-10., 0., 0.], 1.), ([10., 0., 0.], 1.), (eye, 0.)];
        let mut empty = Proximity::FAR;
        empty.include(-11., eye, &gap);
        let mut close = empty;
        close.include(-3., eye, &[([2., 0., 0.], 2.)]);
        close.include(-11., eye, &gap);
        assert!(close.compare(empty).is_lt());
        assert!(empty.compare(close).is_gt());
        let mut other = Proximity::FAR;
        other.include(-5., eye, &[(eye, 5.)]);
        assert!(other.compare(close).is_eq());
        let mut further = Proximity::FAR;
        further.include(0.25, eye, &[([1.25, 0., 0.], 1.)]);
        assert!(empty.compare(further).is_lt());
    }

    fn loading() -> Option<(crate::render::Gpu, TextureManager, SyncSender<Ready>)> {
        let gpu = crate::render::Gpu::take()?;
        let mut manager = TextureManager::new(&gpu.device, &gpu.queue, false, 1);
        manager.base = 512;
        let (orders, _read) = mpsc::channel();
        let (send, ready) = mpsc::sync_channel(1);
        manager.near.link = Some(Link { orders, ready });
        Some((gpu, manager, send))
    }

    #[test]
    fn a_texture_first_seen_on_the_player_returns_to_original_too() {
        let Some((gpu, mut manager, _send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let key = "arme.dds";
        manager.base = 1024;
        manager.side = 4096;
        manager.next_side = 1024;
        manager.memory = 2 << 20; // Même fond 1K dans les deux sens.
        let worn = manager.insert_whole(&device, &queue, key, fabric(255));
        assert!(Arc::ptr_eq(&worn, &manager.get_whole(key).unwrap()));
        assert!(!manager.stale());

        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        let original = manager.get_whole(key).unwrap();
        assert_eq!(manager.diffuse_views[&(key.to_owned(), 0)].texture().width(), 1024);
        assert!(manager.current(&worn).is_some_and(|now| Arc::ptr_eq(&now, &original)));

        // L'arme peut rester en main quand le joueur revient au réglage plus fin.
        manager.next_side = 4096;
        assert!(!manager.stale());
        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert!(manager.get_whole(key).is_none());
        assert!(manager.near.names.contains_key(&variant(key)));
    }

    #[test]
    fn a_full_mask_does_not_make_the_normal_from_the_same_path_full() {
        let Some((gpu, mut manager, _send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let levels = vec![(8, 16, vec![255; 512]), (4, 8, vec![255; 128])];
        let img = PreparedTexture::Dds(DdsImage::from_levels(crate::formats::dds::DdsFormat::Rgba8, levels, false));
        let mut wall = variant("mur.dds");
        let path = "mur_n.dds";
        wall.normal = Some(path.into());
        manager.base = 8;
        manager.insert_normal(&device, &queue, path, Some(&img), true);
        assert_eq!(manager.normal_views[path].as_ref().unwrap().texture().height(), 8);
        let mask = manager.upload_levels(&device, &queue, path, &img, false, 16).unwrap();
        assert_eq!(mask.texture().height(), 16);
        assert_eq!(manager.sources[path].held, 8);
        assert!(manager.request(wall, 16).normal.is_none());
    }

    #[test]
    fn a_shared_color_still_obeys_its_cutout_and_a_reduced_normal_is_read_again() {
        let Some((_gpu, mut manager, _send)) = loading() else { return };
        let mut leaf = variant("feuille.dds");
        leaf.normal = Some("n.dds".into());
        manager.sources.insert(leaf.color.clone(), Source { side: 512, held: 512, bytes: 512 * 512 });
        manager.sources.insert("n.dds".into(), Source { side: 2048, held: 512, bytes: 4 * MIB });
        manager.diffuse_views.insert((leaf.color.clone(), 128), manager.white.clone());
        manager.normal_views.insert("n.dds".into(), Some(manager.flat.clone()));
        assert!(manager.request(leaf.clone(), 2048).color.is_none());
        leaf.threshold = 128;
        let request = manager.request(leaf.clone(), 2048);
        assert!(request.color.is_some());
        assert!(request.normal.is_none());
        manager.sources.get_mut("n.dds").unwrap().held = 2048;
        assert!(manager.request(leaf, 2048).normal.is_some());
    }

    /// Même sans matériel pour les rayons, reproduire les vues que le rendu conserve pour eux.
    #[test]
    fn replacing_and_evicting_nearby_textures_releases_their_views() {
        let Some((gpu, mut manager, send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let wall = variant("mur.dds");
        let base = manager.default_bind_group();
        manager.keep(&wall.color, base.clone());
        manager.near.offer(&wall.color);
        manager.near.order = Some(Arc::new(Order { source: Weak::new(), wanted: Vec::new() }));
        let remember = |manager: &mut TextureManager, group: &Arc<wgpu::BindGroup>| {
            let views = [manager.white.clone(), manager.black.clone()];
            manager.painted.get_mut().unwrap().insert(address(group), (Arc::downgrade(group), views));
        };
        remember(&mut manager, &base);
        for side in [2048, 1024, 2048] {
            manager.near.wanted.insert(wall.clone(), side);
            let sharp = Sharp { variant: wall.clone(), side, color: manager.white.clone(), normal: None, cost: MIB };
            assert!(send.send(Ready::Install(sharp)).is_ok());
            manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
            let current = manager.near.shown(base.clone());
            assert!(!Arc::ptr_eq(&base, &current));
            remember(&mut manager, &current);
            assert_eq!(manager.painted.get_mut().unwrap().len(), 2, "seules la base et la dernière restent");
        }

        // Arrivé ailleurs sans place, le mur perd sa version de près.
        manager.source = Some(Arc::new(VirtualFileSystem::default()));
        manager.memory = 0;
        manager.rank(&device, &mut [], [0.; 3], 1, true);
        assert!(manager.near.live.is_empty());
        let views = manager.painted.get_mut().unwrap();
        assert_eq!(views.len(), 1);
        assert!(views.contains_key(&address(&base)));
    }

    #[test]
    fn a_reloaded_pack_cannot_take_the_previous_image_with_the_same_name_and_size() {
        let Some((gpu, mut manager, send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let key = variant("mur.dds");
        let old = Sharp { variant: key.clone(), side: 2048, color: manager.white.clone(), normal: None, cost: 4 };
        assert!(send.send(Ready::Install(old)).is_ok());

        // Le changement de pack peut arriver entre l'envoi et l'image suivante.
        manager.near.clear();
        manager.near.order = Some(Arc::new(Order { source: Weak::new(), wanted: vec![manager.request(key.clone(), 2048)] }));
        manager.near.wanted.insert(key.clone(), 2048);
        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert!(!manager.near.live.contains_key(&key));
        assert_eq!(manager.near.wanted[&key], 2048);
    }

    // Une matière du décor aussi portée par le joueur. La ligne de 2048 texels suffit à
    // produire deux groupes différents sans avoir à charger un personnage complet.
    fn fabric(shade: u8) -> PreparedTexture {
        let levels = vec![(2048, 2, vec![shade; 16384]), (1024, 1, vec![shade; 4096])];
        PreparedTexture::Dds(DdsImage::from_levels(crate::formats::dds::DdsFormat::Rgba8, levels, false))
    }

    #[test]
    fn large_background_views_count_their_levels_once_and_leave_with_the_scene() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 2048;
        manager.next_side = 2048;
        let key = "tenue.dds";
        manager.insert_whole(device, queue, key, fabric(93));
        let total = manager.cache_bytes();
        // Une seule source. Le décor garde 1024 × 1, la tenue garde les deux niveaux.
        assert_eq!(manager.cache_detail(), (1024, 1, 16384 + 4096));
        assert_eq!(manager.cache_bytes(), total);
        manager.next_side = 1024;
        manager.poll_near(device, queue, &mut [], [0.; 3], 0, false);
        assert_eq!(manager.cache_detail(), (1024, 1, 0));
        manager.clear();
        assert_eq!(manager.cache_detail(), (1024, 0, 0));
    }

    #[test]
    fn a_worn_texture_unavailable_to_scenery_takes_its_own_space_once() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.memory = 256 << 20;
        manager.base = 1024;
        manager.side = 2048;
        manager.next_side = 2048;
        let free = manager.room();
        let key = "tenue.dds";
        let worn = manager.insert_whole(&device, &queue, key, fabric(93));
        assert!(!Arc::ptr_eq(&worn, &manager.get(key).unwrap()));
        // Le fond garde le niveau 1024 × 1, le vêtement ses deux niveaux RGBA.
        let total = 4096 + 16384 + 4096;
        assert_eq!(manager.cache_bytes(), (total, 0, 256 << 20));
        assert!(Arc::ptr_eq(&worn, &manager.get_whole(key).unwrap()));
        assert_eq!(free - manager.room(), total as usize);
        manager.next_side = 1024;
        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert_eq!(manager.cache_bytes().0, 4096);
        assert!(manager.current(&worn).is_some());
        manager.clear();
        assert_eq!(free, manager.room());
    }

    #[test]
    fn a_missing_sharper_normal_does_not_duplicate_a_complete_color() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 4096;
        let key = "manteau.dds|plis_n.dds";
        // La normale est réduite et sa source n'est plus disponible.
        manager.insert_normal(&device, &queue, "plis_n.dds", Some(&fabric(128)), true);
        let color = || PreparedTexture::Dds(DdsImage::from_levels(crate::formats::dds::DdsFormat::Rgba8,
            vec![(4, 2, vec![130; 32])], false));
        let base = manager.insert_ready(&device, &queue, key, &color(), super::super::Opacity::Solid);
        let before = manager.cache_bytes();
        let worn = manager.insert_whole(&device, &queue, key, color());
        assert!(Arc::ptr_eq(&base, &worn));
        assert_eq!(manager.cache_bytes(), before);
        assert!(manager.get_whole(key).is_none());
    }

    #[test]
    fn forgetting_a_worn_texture_gives_the_memory_back_without_resetting_the_scene() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 2048;
        let key = "avant-bras.dds";
        manager.insert_whole(&device, &queue, key, fabric(200));
        let a = manager.cache_bytes().0;
        manager.insert_whole(&device, &queue, "epaule.dds", fabric(200));
        assert_eq!(manager.cache_bytes().0, 2 * a);
        manager.forget(|path| path == key);
        assert_eq!(manager.cache_bytes().0, a);
        assert_eq!(a, 24576);
        manager.restart();
        assert_eq!(manager.cache_bytes().0, 0);
    }

    #[test]
    fn two_worn_materials_share_a_color_but_respect_its_cutout() {
        let Some((gpu, mut manager, _)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 2048;
        let first = "tissu.dds||||100";
        let second = "tissu.dds|absent.dds|||100";
        let third = "tissu.dds||||128";
        for key in [first, second, third] {
            manager.insert_whole(&device, &queue, key, fabric(230));
        }
        assert_eq!(manager.worn.len(), 2);
        assert_eq!(manager.cache_bytes().0, 2 * 24576);
        assert!(!Arc::ptr_eq(&manager.get_whole(first).unwrap(), &manager.get_whole(second).unwrap()));
        manager.forget(|s| s == first);
        assert_eq!(manager.cache_bytes().0, 2 * 24576);
        manager.forget(|s| s == second);
        assert_eq!(manager.cache_bytes().0, 2 * 4096 + 20480);
        manager.retire_whole();
        assert_eq!(manager.cache_bytes().0, 2 * 4096);
    }

    #[test]
    fn returning_to_original_rebinds_a_whole_texture_already_on_screen() {
        use crate::render::{BlendMode, Layer, meshes};
        let Some((gpu, mut manager, _send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 4096;
        manager.next_side = 1024;
        let key = "veste.dds";
        let base = manager.insert_ready(&device, &queue, key, &fabric(255), super::super::Opacity::Solid);
        let worn = manager.insert_whole(&device, &queue, key, fabric(255));
        assert!(!manager.stale() && !Arc::ptr_eq(&base, &worn));

        let part = || meshes::Piece::own(device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: 4, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false,
        }));
        let mut groups = [DrawGroup::blank(part(), part(), 3, 3, worn.clone(), BlendMode::Opaque, Layer::Cutout, 1)];
        manager.poll_near(&device, &queue, &mut groups, [0.; 3], 1, false);
        assert!(Arc::ptr_eq(&base, &groups[0].texture));
        assert!(Arc::ptr_eq(&base, &manager.current(&worn).unwrap()));
    }

    #[test]
    fn a_stowed_weapon_with_a_whole_texture_follows_pack_replacements() {
        let Some((gpu, mut manager, _send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 2048;
        manager.next_side = 2048;
        let key = "arme.dds";
        let base = manager.insert_ready(&device, &queue, key, &fabric(255), super::super::Opacity::Solid);
        let stowed = manager.insert_whole(&device, &queue, key, fabric(255));
        assert!(!Arc::ptr_eq(&base, &stowed));
        for shade in [128, 64] {
            manager.reread();
            manager.restart();
            let (_, fresh) = manager.renew(&device, &queue, key, fabric(shade), super::super::Opacity::Solid).unwrap();
            assert!(manager.current(&stowed).is_some_and(|now| Arc::ptr_eq(&now, &fresh)));
        }
        manager.clear();
        assert!(manager.current(&stowed).is_none());
    }

    #[test]
    fn returning_to_base_quality_releases_the_pending_uploads() {
        let Some((gpu, mut manager, send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        manager.base = 1024;
        manager.side = 2048;
        manager.next_side = 1024;
        manager.near.offer("mur.dds");
        let old = Sharp { variant: variant("mur.dds"), side: 2048, color: manager.white.clone(), normal: None, cost: 4 };
        assert!(send.send(Ready::Install(old)).is_ok());

        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert_eq!(manager.side, manager.base);
        // Les matières restent connues si le joueur remonte ensuite la qualité.
        assert!(manager.near.names.contains_key(&variant("mur.dds")));
        // Un lecteur arrêté sur la file pleine doit être libéré.
        assert!(matches!(send.try_send(Ready::Done(Weak::new())), Err(mpsc::TrySendError::Disconnected(_))));
    }

    #[test]
    fn an_old_size_remains_visible_but_does_not_count_as_ready() {
        let Some((gpu, mut manager, _send)) = loading() else { return };
        let device = &gpu.device;
        let key = variant("mur.dds");
        manager.near.wanted.insert(key.clone(), 1024);
        let color = manager.white.clone();
        let wall = |side| Sharp { variant: key.clone(), side, color: color.clone(), normal: None, cost: 4 };
        assert!(manager.install(&device, wall(1024)));
        assert_eq!(manager.progress(), (1, 1));
        manager.near.wanted.insert(key.clone(), 2048);
        manager.near.wanted.insert(variant("sol.dds"), 2048);
        assert_eq!(manager.progress(), (0, 2));
        assert!(manager.install(&device, wall(2048)));
        assert_eq!(manager.progress(), (1, 2));
    }

    #[test]
    fn only_the_latest_completion_ends_the_wait_for_a_missing_image() {
        let Some((gpu, mut manager, send)) = loading() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let request = || Arc::new(Order { source: Weak::new(), wanted: vec![manager.request(variant("absente.dds"), 2048)] });
        let (old, current) = (request(), request());
        manager.near.order = Some(current.clone());
        manager.near.wanted.insert(variant("absente.dds"), 2048);
        assert!(send.send(Ready::Done(Arc::downgrade(&old))).is_ok());
        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert_eq!(manager.progress(), (0, 1));
        assert!(send.send(Ready::Done(Arc::downgrade(&current))).is_ok());
        manager.poll_near(&device, &queue, &mut [], [0.; 3], 0, false);
        assert_eq!(manager.progress(), (0, 0));
        assert!(manager.near.order.is_none());
    }

    #[test]
    fn a_worker_answers_an_empty_order_and_stops_with_its_owner() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut loader = Loader::default();
        assert!(loader.connect(&device, &queue, true));
        let link = loader.link.take().unwrap();
        let missing = Request { variant: variant("rien.dds"), side: 2048, color: None, normal: None };
        for wanted in [Vec::new(), vec![missing]] {
            let order = Arc::new(Order { source: Weak::new(), wanted });
            link.orders.send(order.clone()).unwrap();
            let answer = link.ready.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(matches!(answer, Ready::Done(o) if o.as_ptr() == Arc::as_ptr(&order)));
        }
        drop(link.orders);
        assert_eq!(link.ready.recv_timeout(Duration::from_secs(20)).err(), Some(RecvTimeoutError::Disconnected));
    }
}
