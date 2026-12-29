//! Les pièces mobiles du décor : portes, couvercles de coffre, interrupteurs.
//!
//! Le jeu n'anime pas une porte comme il fait marcher un personnage. Le fichier de la porte porte
//! ses propres séquences — `Open` et `Close` —, et chacune déplace des **nœuds** : un battant, une
//! poignée, les deux moitiés d'un sas. Sur les 1 650 portes posées qui ne mènent pas ailleurs,
//! 1 459 ont ces deux séquences, et 3 994 coffres avec elles.
//!
//! Rien n'est redessiné autrement pour autant. Une porte reste une instance de son modèle, dans le
//! même lot que ses jumelles ; mais chacun de ses sous-maillages reçoit son propre numéro de corps,
//! le moyen qu'a déjà le renderer de déplacer une boîte de conserve poussée du pied. Une porte
//! immobile ne coûte donc rien de plus qu'un mur, et une porte qui s'ouvre réécrit une poignée de
//! matrices par image.
//!
//! Les corps solides suivent les mêmes nœuds : une porte ouverte laisse passer.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::leaves::{self, Manner};
use super::{materials, shaders, Renderer};
use crate::formats::esm::EsmContents;
use crate::formats::nif::{self, Animation, CollisionMesh, Glow, NifTransform, Skeleton};
use crate::game::collision::CollisionWorld;
use crate::vfs::VirtualFileSystem;

/// Un modèle articulé, partagé par toutes les références qui le posent.
pub struct Mechanism {
    skeleton: Skeleton,
    sequences: Vec<Animation>,
    /// Nœud qui porte chaque sous-maillage, dans l'ordre du fichier.
    bones: Vec<Option<usize>>,
    /// Leur nom, par lequel une séquence les efface.
    names: Vec<String>,
    /// Centre et rayon de chaque sous-maillage au repos.
    spheres: Vec<([f32; 3], f32)>,
    /// Leur boîte au repos, dans le repère du fichier.
    boxes: Vec<[[f32; 3]; 2]>,
    /// Les corps solides et le nœud de chacun.
    solids: Vec<(Option<usize>, CollisionMesh)>,
    /// La lumière que chaque séquence donne à ses sous-maillages, dans l'ordre des séquences.
    lights: Vec<Vec<(usize, Glow)>>,
    /// La séquence qui les anime sans qu'on la demande.
    ambient: Option<usize>,
    /// Inverse de la pose de repos de chaque nœud, en repère du fichier.
    unrest: Vec<NifTransform>,
    /// Comment s'ouvrent ses battants, quand c'est une porte de passage.
    manner: Manner,
}

/// Un battant : les nœuds qui le portent, avec la place de leur parent dans le modèle et leur pose de repos,
/// et sa boîte fermée.
#[derive(Clone)]
struct Leaf {
    hung: Vec<(String, NifTransform, NifTransform)>,
    low: [f32; 3],
    high: [f32; 3],
}

impl Mechanism {
    /// Lit un modèle, s'il a de quoi bouger : une séquence qui déplace au moins un de ses nœuds,
    /// et qui n'est pas son ambiance — celle-là, le renderer la joue déjà tout seul.
    pub fn load(vfs: &VirtualFileSystem, path: &str) -> Option<Self> {
        let model = nif::parse_articulated(&vfs.read_mesh(path).ok()?).ok()?;
        let moves = |s: &Animation| {
            s.duration() > 0.0
                && !s.name.to_ascii_lowercase().ends_with("idle")
                && (s.tracks.iter().any(|t| model.skeleton.find(&t.bone).is_some())
                    || s.fades.iter().any(|(name, _)| fades_out(&model.sequences, name) && model.model.submeshes.iter().any(|sub| &sub.name == name)))
        };
        let idle = |s: &Animation| s.name.to_ascii_lowercase().ends_with("idle");
        let mut lights = vec![Vec::new(); model.sequences.len()];
        for (part, sub) in model.model.submeshes.iter().enumerate() {
            for (sequence, glow) in &sub.animation.orders {
                lights[*sequence].push((part, glow.clone()));
            }
        }
        // Une enseigne ne bouge pas, mais un script l'allume et l'éteint.
        let mut told = model.sequences.iter().zip(&lights).filter(|(s, _)| !idle(s));
        if !model.sequences.iter().any(moves) && !told.any(|(_, lights)| !lights.is_empty()) {
            return None;
        }
        // Une pièce dont la peau tire sur plusieurs os n'est pas rigide : la déplacer d'un bloc la
        // casserait. Aucune porte du jeu n'est dans ce cas.
        let bones = model.model.submeshes.iter().map(|sub| {
            let skin = sub.skin.as_ref().filter(|skin| skin.bones.len() == 1)?;
            model.skeleton.find(&skin.bones[0])
        });
        Some(Self {
            bones: bones.collect(),
            names: model.model.submeshes.iter().map(|sub| sub.name.clone()).collect(),
            spheres: model.model.submeshes.iter().map(super::world::submesh_bounding_sphere).collect(),
            boxes: model.model.submeshes.iter().map(extent).collect(),
            solids: model.solids,
            ambient: model.sequences.iter().position(idle).filter(|&s| !lights[s].is_empty()),
            lights,
            unrest: model.skeleton.rest_pose().iter().map(NifTransform::inverse).collect(),
            skeleton: model.skeleton,
            sequences: model.sequences,
            manner: Manner::Hinged(None),
        })
    }

    /// Donne des gonds à une porte que le jeu a figée, parce qu'elle mène ailleurs et ne s'ouvrait donc
    /// jamais : 726 des 1 108 portes de passage. Le modèle tourne d'un bloc, ou en deux moitiés pour une
    /// porte double ([`leaves`]). Ses séquences ont leurs propres noms ([`swing`]) : pour le jeu, elle reste
    /// sans séquence.
    pub fn hinged(vfs: &VirtualFileSystem, path: &str) -> Option<Self> {
        let mut read = nif::parse_articulated(&vfs.read_mesh(path).ok()?).ok()?;
        let manner = leaves::manner(path, &read.model.submeshes);
        leaves::part(&mut read.model, path);
        let parts = &read.model.submeshes;
        let boxes: Vec<_> = parts.iter().map(extent).collect();
        let (low, high) = union(boxes.iter())?;
        let still = NifTransform::identity();
        let (wide, middle) = { let wide = leaves::axes(low, high).1; (wide, (low[wide] + high[wide]) / 2.0) };
        let hung = |name: &str| vec![(name.to_string(), still, still)];
        // Le nœud de chaque moitié, d'après leur rang.
        let bone = |rank: usize| 1 + usize::from(manner.is_double() && rank % 2 == 1);
        let mut names = vec!["Chambranle", LEAF];
        let mut halves = vec![Leaf { hung: hung(LEAF), low, high }];
        let mut solids: Vec<(Option<usize>, CollisionMesh)> = Vec::new();
        if manner.is_double() {
            names.push(OTHER_LEAF);
            halves[0].high[wide] = middle;
            halves.push(Leaf { hung: hung(OTHER_LEAF), low, high });
            halves[1].low[wide] = middle;
            for (_, mesh) in &read.solids {
                let split = leaves::part_solid(mesh, low, high).into_iter().zip([Some(1), Some(2)]);
                solids.extend(split.filter(|(half, _)| !half.is_empty()).map(|(half, bone)| (bone, half)));
            }
        } else {
            solids.extend(read.solids.into_iter().map(|(_, mesh)| (Some(1), mesh)));
        }
        let sequences = swings(manner, &halves);
        Some(Self {
            // La piste d'une racine se lit en chemin parcouru depuis son début, voir `Mechanism::pose` : le
            // battant pend donc sous un nœud immobile, sans quoi se fermer partirait de la porte close.
            unrest: vec![still; names.len()],
            skeleton: Skeleton {
                bones: names.iter().enumerate()
                    .map(|(i, name)| nif::Bone { name: name.to_string(), parent: (i > 0).then_some(0), rest: still })
                    .collect(),
            },
            bones: (0..parts.len()).map(|rank| Some(bone(rank))).collect(),
            names: vec![String::new(); parts.len()],
            spheres: parts.iter().map(super::world::submesh_bounding_sphere).collect(),
            boxes,
            solids,
            lights: vec![Vec::new(); sequences.len()],
            sequences,
            ambient: None,
            manner,
        })
    }

    /// Ajoute à une porte du jeu les façons de s'ouvrir des portes sans séquence, autour de ses propres gonds.
    /// Au saloon, la porte du dehors et celle du dedans s'ouvrent chacune loin du joueur, donc l'une vers la
    /// salle et l'autre vers la rue : ouvertes ensemble, il faut que l'une suive l'autre. Celles qui
    /// coulissent n'ont pas de sens où s'ouvrir, et gardent leur seule séquence.
    fn versatile(mut self) -> Self {
        let Some(open) = self.sequence("Open") else { return self };
        let moved: Vec<usize> = self.sequences[open].tracks.iter().filter_map(|t| self.skeleton.find(&t.bone)).collect();
        let bones = &self.skeleton.bones;
        let above = |bone: usize| std::iter::successors(bones[bone].parent, |&up| bones[up].parent).any(|up| moved.contains(&up));
        let world = self.skeleton.rest_pose();
        let Some((low, high)) = self.leaf_box() else { return self };
        let (_, wide) = leaves::axes(low, high);
        let (height, width) = (high[2] - low[2], high[wide] - low[wide]);
        let mut pose: Vec<NifTransform> = bones.iter().map(|b| b.rest).collect();
        self.pose(&mut pose, open, self.sequences[open].stop);
        let after = self.skeleton.to_world(&pose);

        // Chaque nœud qui bouge de lui-même, sa boîte, et le bord autour duquel il tourne.
        let mut found: Vec<(Leaf, bool)> = Vec::new();
        for &bone in moved.iter().filter(|&&bone| !above(bone)) {
            let Some(parent) = bones[bone].parent else { continue };
            let under = |part: usize| self.bones[part].is_some_and(|b| std::iter::successors(Some(b), |&up| bones[up].parent).any(|up| up == bone));
            let Some((low, high)) = union((0..self.parts()).filter(|&part| under(part)).map(|part| &self.boxes[part])) else { continue };
            let turned = NifTransform::combine(&after[bone], &self.unrest[bone]);
            // Le cosinus de l'angle dont il a tourné autour de la verticale ; un volant ou un verrou n'est pas
            // un battant.
            if turned.rotation[0][0] > 0.7 || turned.rotation[2][2] < 0.9 || high[2] - low[2] < 0.8 * height {
                continue;
            }
            let shift = |edge: f32| {
                let mut p: [f32; 3] = std::array::from_fn(|k| (low[k] + high[k]) / 2.0);
                p[wide] = edge;
                let q = turned.apply_point(p);
                (q[0] - p[0]).hypot(q[1] - p[1])
            };
            let upper = shift(high[wide]) < shift(low[wide]);
            found.push((Leaf { hung: vec![(bones[bone].name.clone(), world[parent], bones[bone].rest)], low, high }, upper));
        }
        // Un battant peut tenir à plusieurs nœuds : ceux qui partagent ses gonds tournent avec lui.
        let mut halves: Vec<Leaf> = Vec::new();
        for upper in [false, true] {
            let same = found.iter().filter(|(_, side)| *side == upper).map(|(leaf, _)| leaf);
            halves.extend(same.fold(None, |whole: Option<Leaf>, leaf| Some(match whole {
                None => leaf.clone(),
                Some(mut whole) => {
                    whole.low = std::array::from_fn(|k| whole.low[k].min(leaf.low[k]));
                    whole.high = std::array::from_fn(|k| whole.high[k].max(leaf.high[k]));
                    whole.hung.extend(leaf.hung.iter().cloned());
                    whole
                }
            })));
        }
        // Un sas qui coulisse a parfois une pièce haute qui pivote : elle ne ferme pas le passage.
        if halves.iter().map(|half| half.high[wide] - half.low[wide]).sum::<f32>() < 0.8 * width {
            return self;
        }
        self.manner = match (&halves[..], found.first()) {
            ([], _) | (_, None) => return self,
            ([_], Some((_, upper))) => Manner::Hinged(Some(*upper)),
            _ => Manner::Double,
        };
        self.sequences.extend(swings(self.manner, &halves));
        self.lights.resize(self.sequences.len(), Vec::new());
        self
    }

    /// Ces nœuds bougent-ils quand la porte s'ouvre ?
    fn hanging(&self) -> Vec<bool> {
        let moved: Vec<usize> = match self.sequence("Open") {
            Some(open) => self.sequences[open].tracks.iter().filter_map(|t| self.skeleton.find(&t.bone)).collect(),
            None => (1..self.skeleton.bones.len()).collect(),
        };
        let hangs = |bone: usize| std::iter::successors(Some(bone), |&up| self.skeleton.bones[up].parent).any(|up| moved.contains(&up));
        (0..self.skeleton.bones.len()).map(hangs).collect()
    }

    /// Ces sous-maillages bougent-ils quand la porte s'ouvre ? Le chambranle, lui, reste.
    fn leaves(&self) -> Vec<bool> {
        let hanging = self.hanging();
        self.bones.iter().map(|bone| bone.is_some_and(|bone| hanging[bone])).collect()
    }

    /// La boîte fermée de ce qui s'ouvre, dans le repère du modèle.
    pub fn leaf_box(&self) -> Option<([f32; 3], [f32; 3])> {
        let leaves = self.leaves();
        union(self.boxes.iter().zip(leaves).filter(|(_, leaf)| *leaf).map(|(bounds, _)| bounds))
    }

    /// Où sont ses gonds, dans le repère du modèle, quand on le sait.
    #[cfg(test)]
    pub fn hinge_at(&self) -> Option<[f32; 3]> {
        let Manner::Hinged(Some(upper)) = self.manner else { return None };
        let (low, high) = self.leaf_box()?;
        let mut at: [f32; 3] = std::array::from_fn(|k| (low[k] + high[k]) / 2.0);
        let wide = leaves::axes(low, high).1;
        at[wide] = if upper { high[wide] } else { low[wide] };
        Some(at)
    }

    /// Combien de numéros de corps réclame chaque exemplaire.
    pub fn parts(&self) -> usize {
        self.bones.len()
    }

    fn sequence(&self, name: &str) -> Option<usize> {
        self.sequences.iter().position(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Quels sous-maillages une séquence efface à cet instant. Une image suffit à toutes celles du jeu : on
    /// les ôte à mi-chemin, sans fondu.
    fn fade(&self, faded: &mut [bool], sequence: usize, time: f32) {
        for (name, keys) in self.sequences[sequence].fades.iter().filter(|(name, _)| fades_out(&self.sequences, name)) {
            // `sample` recommence au début une fois la dernière clé passée.
            let opacity = match keys.keys.last() {
                Some(&(end, last)) if time >= end => last,
                _ => keys.sample(time),
            };
            for (part, _) in self.names.iter().enumerate().filter(|(_, other)| *other == name) {
                faded[part] = opacity < 0.5;
            }
        }
    }

    /// Ce que devient chaque nœud à un instant d'une séquence, à partir de la pose `pose`, qui
    /// garde celle des nœuds que la séquence ne cite pas.
    fn pose(&self, pose: &mut [NifTransform], sequence: usize, time: f32) {
        let sequence = &self.sequences[sequence];
        for track in &sequence.tracks {
            let Some(bone) = self.skeleton.find(&track.bone) else { continue };
            let still = self.skeleton.bones[bone].rest;
            let at = |time: f32| {
                let translation = track.translation.sample(time).unwrap_or(still.translation);
                let scale = track.scale.sample(time).map_or(still.scale, |s| s[0]);
                match track.rotation.sample(time) {
                    Some(q) => NifTransform::from_quaternion(q, translation, scale),
                    None => NifTransform { translation, scale, ..still },
                }
            };
            // La racine n'a pas de pose propre : celle de la référence l'a remplacée. On ne garde
            // donc de sa piste que le chemin parcouru depuis le début.
            pose[bone] = match self.skeleton.bones[bone].parent {
                Some(_) => at(time),
                None => NifTransform::combine(&at(sequence.start).inverse(), &at(time)),
            };
        }
    }
}

/// Les séquences font-elles paraître et disparaître cette forme, au lieu d'en faire varier le reflet ? Il
/// faut les regarder ensemble : le maïs reste opaque tout le long de l'une et absent tout le long de l'autre.
fn fades_out(sequences: &[Animation], name: &str) -> bool {
    let keys = sequences.iter().flat_map(|s| &s.fades).filter(|(other, _)| other == name).flat_map(|(_, keys)| &keys.keys);
    let ends = keys.fold((f32::MAX, f32::MIN), |(lo, hi), &(_, v)| (lo.min(v), hi.max(v)));
    ends.0 < 0.05 && ends.1 > 0.95
}

/// Lit d'un coup les mécanismes d'une série de modèles. Ceux qui ne bougent pas n'y figurent pas, sauf
/// ceux de `doors`, qui sont des portes de passage : à ceux-là on donne des gonds.
pub fn load_mechanisms<'a>(
    vfs: &VirtualFileSystem,
    paths: impl Iterator<Item = &'a String>,
    doors: &HashSet<String>,
) -> HashMap<String, Arc<Mechanism>> {
    use rayon::prelude::*;
    let paths: Vec<&String> = paths.collect();
    let read = |path: &String| {
        match (Mechanism::load(vfs, path), doors.contains(path)) {
            (Some(own), true) => Some(own.versatile()),
            (None, true) => Mechanism::hinged(vfs, path),
            (own, false) => own,
        }
    };
    paths.into_par_iter().filter_map(|path| Some((path.clone(), Arc::new(read(path)?)))).collect()
}

/// Le nœud des portes à qui l'on donne des gonds.
const LEAF: &str = "Battant";
/// Celui de la seconde moitié d'une porte double.
const OTHER_LEAF: &str = "Second battant";
/// Le temps que met une telle porte à s'ouvrir, en secondes : celui des portes animées du jeu.
const SWING: f32 = 0.9;

/// La séquence qui ouvre une porte sans séquence : ses gonds sur le bord haut ou bas de son grand axe, le
/// sens, et si elle s'ouvre ou se ferme.
pub fn swing(right: bool, clockwise: bool, open: bool) -> String {
    let of = |yes: bool, a: &'static str, b: &'static str| if yes { a } else { b };
    format!("{}{}{}", of(open, "Ouvre", "Ferme"), of(right, "Haut", "Bas"), of(clockwise, "Horaire", "Direct"))
}

/// Les façons de s'ouvrir de ces battants, ouverture et fermeture. Un battant seul tourne autour de l'un ou
/// l'autre bord et dans les deux sens. Deux battants tournent chacun autour du sien, ensemble vers l'avant ou
/// l'arrière : le sens dit est celui du premier. Un panneau coulisse d'un côté ou de l'autre.
fn swings(manner: Manner, halves: &[Leaf]) -> Vec<Animation> {
    let Some(whole) = halves.first() else { return Vec::new() };
    let low: [f32; 3] = std::array::from_fn(|k| halves.iter().map(|h| h.low[k]).fold(whole.low[k], f32::min));
    let high: [f32; 3] = std::array::from_fn(|k| halves.iter().map(|h| h.high[k]).fold(whole.high[k], f32::max));
    let (thin, wide) = leaves::axes(low, high);
    let (edges, senses): (&[bool], &[bool]) = match manner {
        Manner::Hinged(_) => (&[false, true], &[false, true]),
        Manner::Double => (&[false], &[false, true]),
        Manner::Slide => (&[false, true], &[false]),
        Manner::DoubleSlide | Manner::Rise => (&[false], &[false]),
    };
    let mut sequences = Vec::new();
    for &right in edges {
        for &clockwise in senses {
            for open in [true, false] {
                let tracks = halves.iter().enumerate().flat_map(|(rank, half)| {
                    let upper = if halves.len() > 1 { rank == 1 } else { right };
                    let motion = match manner {
                        Manner::Hinged(_) | Manner::Double => {
                            let mut hinge = [0.0; 3];
                            hinge[wide] = if upper { half.high[wide] } else { half.low[wide] };
                            hinge[thin] = (half.low[thin] + half.high[thin]) / 2.0;
                            Motion::Turn { hinge, clockwise: clockwise != (rank == 1) }
                        }
                        Manner::Slide | Manner::DoubleSlide => {
                            let mut way = [0.0; 3];
                            way[wide] = (half.high[wide] - half.low[wide]) * if upper { 0.97 } else { -0.97 };
                            Motion::Glide(way)
                        }
                        Manner::Rise => Motion::Glide([0.0, 0.0, 0.95 * (half.high[2] - half.low[2])]),
                    };
                    moving(motion, open, &half.hung)
                });
                sequences.push(Animation {
                    name: swing(right, clockwise, open), start: 0.0, stop: SWING, tracks: tracks.collect(), ..Default::default()
                });
            }
        }
    }
    sequences
}

/// Ce que fait un battant.
#[derive(Clone, Copy)]
enum Motion {
    /// Un quart de tour autour d'un axe vertical.
    Turn { hinge: [f32; 3], clockwise: bool },
    Glide([f32; 3]),
}

/// Les pistes d'un battant, en dix-sept clés : entre deux, le bord des gonds ne s'écarte pas du chambranle
/// d'un centième d'unité.
fn moving(motion: Motion, open: bool, hung: &[(String, NifTransform, NifTransform)]) -> Vec<nif::BoneTrack> {
    const KEYS: usize = 16;
    let mut keys = vec![(Vec::new(), Vec::new()); hung.len()];
    for key in 0..=KEYS {
        let t = key as f32 / KEYS as f32;
        // Une main la pousse, puis elle s'arrête d'elle-même.
        let eased = t * t * (3.0 - 2.0 * t);
        let part = if open { eased } else { 1.0 - eased };
        let turn = match motion {
            Motion::Glide(way) => NifTransform { translation: way.map(|v| v * part), ..NifTransform::identity() },
            Motion::Turn { hinge: [x, y, _], clockwise } => {
                let angle = 95f32.to_radians() * if clockwise { -part } else { part };
                let (s, c) = angle.sin_cos();
                NifTransform::from_quaternion(
                    [(angle / 2.0).cos(), 0.0, 0.0, (angle / 2.0).sin()],
                    [x - (x * c - y * s), y - (x * s + y * c), 0.0],
                    1.0,
                )
            }
        };
        for ((_, parent, rest), (rotation, translation)) in hung.iter().zip(&mut keys) {
            let placed = NifTransform::combine(&turn, &NifTransform::combine(parent, rest));
            let local = NifTransform::combine(&parent.inverse(), &placed);
            let mut q = local.to_quaternion();
            // Les deux quaternions opposés disent la même rotation : prendre le plus proche du précédent.
            if rotation.last().is_some_and(|(_, last): &(f32, [f32; 4])| (0..4).map(|k| last[k] * q[k]).sum::<f32>() < 0.0) {
                q = q.map(|v| -v);
            }
            rotation.push((t * SWING, q));
            translation.push((t * SWING, local.translation));
        }
    }
    let tracks = hung.iter().zip(keys).map(|((bone, ..), (rotation, translation))| nif::BoneTrack {
        bone: bone.clone(),
        translation: nif::Curve::Keys(translation),
        rotation: nif::Curve::Keys(rotation),
        ..Default::default()
    });
    tracks.collect()
}

fn extent(part: &nif::NifSubMesh) -> [[f32; 3]; 2] {
    part.positions.iter().fold([[f32::MAX; 3], [f32::MIN; 3]], |[low, high], p| {
        [std::array::from_fn(|k| low[k].min(p[k])), std::array::from_fn(|k| high[k].max(p[k]))]
    })
}

fn union<'a>(boxes: impl Iterator<Item = &'a [[f32; 3]; 2]>) -> Option<([f32; 3], [f32; 3])> {
    let filled = boxes.filter(|b| b[0][0] <= b[1][0]).copied();
    let all = filled.reduce(|a, b| {
        [std::array::from_fn(|k| a[0][k].min(b[0][k])), std::array::from_fn(|k| a[1][k].max(b[1][k]))]
    })?;
    Some((all[0], all[1]))
}

/// Les objets de base dont le modèle peut avoir des séquences à jouer.
pub fn may_move(contents: &EsmContents, base: u32) -> bool {
    contents
        .base_objects
        .get(&base)
        .is_some_and(|base| matches!(&base.kind, b"DOOR" | b"CONT" | b"ACTI" | b"TERM" | b"TACT" | b"FURN"))
}

/// Les modèles des portes qui mènent ailleurs, parmi ces références.
pub fn passages<'a>(contents: &EsmContents, references: impl Iterator<Item = &'a crate::formats::esm::Reference>) -> HashSet<String> {
    let doors = references.filter(|r| r.teleport.is_some()).filter_map(|r| contents.base_objects.get(&r.base_id));
    doors.filter(|base| &base.kind == b"DOOR").map(|base| base.model.clone()).collect()
}

/// Une pièce posée dans le monde.
struct Fixture {
    form: u32,
    mechanism: Arc<Mechanism>,
    placement: NifTransform,
    /// Premier de ses numéros de corps dans le renderer, un par sous-maillage.
    handles: u32,
    /// Ses corps solides : numéro dans le décor, nœud porteur.
    solids: Vec<(u32, usize)>,
    /// Ceux qui ne suivent aucun nœud : le chambranle, le corps du coffre.
    still: Vec<u32>,
    pose: Vec<NifTransform>,
    /// Les sous-maillages qu'une séquence a effacés.
    faded: Vec<bool>,
    /// Ses battants ont fait demi-tour sur place. Voir [`Fixtures::turn_round`].
    turned: Option<NifTransform>,
    /// Séquence en cours, et l'instant où elle en est.
    playing: Option<(usize, f32)>,
    /// Séquence qui l'éclaire, et depuis quand : une lumière qui boucle n'en finit pas, et ne doit pas
    /// faire passer la pièce pour une porte en train de s'ouvrir.
    lit: Option<(usize, f32)>,
    /// A quitté sa pose d'origine.
    displaced: bool,
    /// Un script l'a retirée de la scène.
    absent: bool,
}

/// Un son qu'une séquence demande au passage (`Sound: DRSMetalOfficeSingle01Open`).
pub struct Cue {
    pub sound: String,
    pub position: [f32; 3],
    /// La référence dont la séquence joue.
    pub form: u32,
}

/// Toutes les pièces mobiles d'un lieu.
#[derive(Default)]
pub struct Fixtures {
    list: Vec<Fixture>,
    by_form: HashMap<u32, usize>,
    /// Rangs de celles qui bougent en ce moment.
    moving: Vec<usize>,
    /// Rangs de celles dont la lumière varie.
    glowing: Vec<usize>,
}

impl Fixtures {
    /// Installe une référence : ses corps solides rejoignent le décor, et ses sous-maillages
    /// répondront aux numéros `handles` et suivants.
    ///
    /// `shapes` sont les coques du mécanisme, déjà enregistrées par [`Fixtures::shapes`].
    pub fn install(
        &mut self,
        form: u32,
        mechanism: &Arc<Mechanism>,
        shapes: &[Option<usize>],
        placement: ([f32; 3], [f32; 3], f32),
        handles: u32,
        collision: &mut CollisionWorld,
    ) {
        let (translation, rotation, scale) = placement;
        let placement = NifTransform { rotation: shaders::placement_rotation(rotation), translation, scale };
        let (mut solids, mut still) = (Vec::new(), Vec::new());
        for (&shape, (bone, _)) in shapes.iter().zip(&mechanism.solids) {
            let Some(shape) = shape else { continue };
            let body = collision.place(shape, translation, placement.rotation, scale);
            match *bone {
                Some(bone) => solids.push((body, bone)),
                None => still.push(body),
            }
        }
        // Un objet que rien ne commande ne sert ici qu'à porter la lumière que son lot a cédée.
        if form == 0 && mechanism.ambient.is_none() {
            return;
        }
        if mechanism.ambient.is_some() {
            self.glowing.push(self.list.len());
        }
        if form != 0 {
            self.by_form.insert(form, self.list.len());
        }
        self.list.push(Fixture {
            form,
            placement,
            handles,
            solids,
            still,
            pose: mechanism.skeleton.bones.iter().map(|b| b.rest).collect(),
            faded: vec![false; mechanism.bones.len()],
            turned: None,
            playing: None,
            lit: mechanism.ambient.map(|s| (s, 0.0)),
            displaced: false,
            absent: false,
            mechanism: mechanism.clone(),
        });
    }

    /// Enregistre une fois pour toutes les coques d'un modèle.
    pub fn shapes(mechanism: &Mechanism, collision: &mut CollisionWorld) -> Vec<Option<usize>> {
        mechanism.solids.iter().map(|(_, mesh)| collision.add_shape(&mesh.vertices, &mesh.triangles)).collect()
    }

    /// Fait paraître ou disparaître une pièce, dans la pose où elle était.
    pub fn set_present(&mut self, form: u32, present: bool, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let Some(&index) = self.by_form.get(&form) else { return };
        let fixture = &mut self.list[index];
        fixture.absent = !present;
        for &body in fixture.still.iter().chain(fixture.solids.iter().map(|(body, _)| body)) {
            collision.set_present(body, present);
        }
        fixture.apply(renderer, collision);
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// La référence est-elle en train de jouer une séquence ?
    pub fn is_moving(&self, form: u32) -> bool {
        self.by_form.get(&form).is_some_and(|&i| self.list[i].playing.is_some())
    }

    /// Lance une séquence. Rend `false` si la référence n'en a pas de ce nom.
    pub fn play(&mut self, form: u32, sequence: &str) -> bool {
        let Some(&index) = self.by_form.get(&form) else { return false };
        let fixture = &mut self.list[index];
        let Some(sequence) = fixture.mechanism.sequence(sequence) else { return false };
        fixture.displaced = true;
        fixture.kindle(index, sequence, &mut self.glowing);
        let played = &fixture.mechanism.sequences[sequence];
        if fixture.mechanism.lights[sequence].is_empty() || !(played.tracks.is_empty() && played.fades.is_empty() && played.text_keys.is_empty()) {
            fixture.playing = Some((sequence, played.start));
            if !self.moving.contains(&index) {
                self.moving.push(index);
            }
        }
        true
    }

    /// `IsAnimPlaying` : cette séquence se joue-t-elle encore ? Sans nom, n'importe laquelle. Une
    /// ambiance que rien n'a demandée ne compte pas.
    pub fn is_playing(&self, form: u32, sequence: Option<&str>) -> bool {
        let Some(fixture) = self.by_form.get(&form).map(|&i| &self.list[i]) else { return false };
        let mechanism = &fixture.mechanism;
        let wanted = |at: usize| sequence.is_none_or(|name| mechanism.sequences[at].name.eq_ignore_ascii_case(name));
        let lit = fixture.lit.filter(|&(at, elapsed)| {
            fixture.displaced && mechanism.lights[at].iter().any(|(_, glow)| !glow.is_over(elapsed))
        });
        fixture.playing.into_iter().chain(lit).any(|(at, _)| wanted(at))
    }

    /// La séquence d'une référence fait-elle elle-même son bruit ?
    pub fn sounds_itself(&self, form: u32, sequence: &str) -> bool {
        self.by_form.get(&form).is_some_and(|&i| {
            let mechanism = &self.list[i].mechanism;
            mechanism
                .sequence(sequence)
                .is_some_and(|s| mechanism.sequences[s].text_keys.iter().any(|(_, key)| sound_of(key).is_some()))
        })
    }

    /// Met d'un coup une référence dans la pose où une séquence la laisse, sans la jouer : une
    /// porte que le joueur avait ouverte avant de sauvegarder.
    pub fn settle(&mut self, form: u32, sequence: &str, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let Some(&index) = self.by_form.get(&form) else { return };
        let fixture = &mut self.list[index];
        let Some(sequence) = fixture.mechanism.sequence(sequence) else { return };
        fixture.playing = None;
        fixture.displaced = true;
        self.moving.retain(|&i| i != index);
        let end = fixture.mechanism.sequences[sequence].stop;
        fixture.mechanism.pose(&mut fixture.pose, sequence, end);
        fixture.mechanism.fade(&mut fixture.faded, sequence, end);
        fixture.apply(renderer, collision);
        fixture.kindle(index, sequence, &mut self.glowing);
    }

    /// Remet tout le lieu dans l'état d'une partie : chaque pièce dérangée revient à sa pose
    /// d'origine, puis celles de `groups` prennent la leur. Charger une sauvegarde referme ainsi
    /// les portes ouvertes depuis.
    pub fn restore(&mut self, groups: &[(u32, String)], renderer: &mut Renderer, collision: &mut CollisionWorld) {
        self.moving.clear();
        for fixture in self.list.iter_mut().filter(|f| f.displaced) {
            fixture.playing = None;
            fixture.displaced = false;
            fixture.pose = fixture.mechanism.skeleton.bones.iter().map(|b| b.rest).collect();
            fixture.faded.fill(false);
            fixture.apply(renderer, collision);
            fixture.lit = fixture.mechanism.ambient.map(|s| (s, 0.0));
            for (part, glow) in fixture.mechanism.lights.iter().flatten() {
                renderer.light_body(fixture.handles + *part as u32, materials::resting(glow));
            }
        }
        self.glowing = (0..self.list.len()).filter(|&i| self.list[i].lit.is_some()).collect();
        for (form, group) in groups {
            self.settle(*form, group, renderer, collision);
        }
    }

    pub fn position(&self, form: u32) -> Option<[f32; 3]> {
        self.by_form.get(&form).map(|&i| self.list[i].placement.translation)
    }

    /// Les références à moins de `radius` d'un point.
    pub fn near(&self, at: [f32; 3], radius: f32, found: &mut dyn FnMut(u32)) {
        for fixture in self.list.iter().filter(|f| f.form != 0) {
            let p = fixture.placement.translation;
            if (0..3).map(|k| (p[k] - at[k]).powi(2)).sum::<f32>() <= radius * radius {
                found(fixture.form);
            }
        }
    }

    /// La boîte fermée de ce qui s'ouvre dans une porte, dans le repère du modèle, et sa pose.
    pub fn leaf(&self, form: u32) -> Option<(NifTransform, [f32; 3], [f32; 3])> {
        let fixture = &self.list[*self.by_form.get(&form)?];
        let (low, high) = fixture.mechanism.leaf_box()?;
        Some((fixture.placement, low, high))
    }

    /// De quel bord sont ses gonds, `true` pour le haut de son grand axe. `None` si rien ne le dit.
    pub fn hinge(&self, form: u32) -> Option<bool> {
        let fixture = &self.list[*self.by_form.get(&form)?];
        match fixture.mechanism.manner {
            Manner::Hinged(edge) => edge.map(|upper| upper != fixture.turned.is_some()),
            _ => None,
        }
    }

    /// A-t-elle fait demi-tour ? Les séquences du jeu ne lui vont plus.
    pub fn is_turned(&self, form: u32) -> bool {
        self.by_form.get(&form).is_some_and(|&i| self.list[i].turned.is_some())
    }

    /// Retourne sur place les battants d'une porte, dos devant : sa poignée passe à l'autre bord.
    ///
    /// Une porte et sa jumelle sont la même, vue de ses deux côtés. Le jeu, qui ne les montre jamais ensemble,
    /// a pourtant mis leurs poignées à des bords opposés dans 144 passages sur 278. Un demi-tour les accorde ;
    /// il reste, pour que la porte refermée ne change pas de poignée sous les yeux.
    pub fn turn_round(&mut self, form: u32, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let Some(&index) = self.by_form.get(&form) else { return };
        let fixture = &mut self.list[index];
        let Some((low, high)) = fixture.mechanism.leaf_box() else { return };
        fixture.turned = match fixture.turned {
            Some(_) => None,
            None => Some(NifTransform {
                rotation: [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]],
                translation: [low[0] + high[0], low[1] + high[1], 0.0],
                scale: 1.0,
            }),
        };
        fixture.apply(renderer, collision);
    }

    /// Où finit le milieu du battant quand cette séquence s'achève, dans le monde.
    pub fn leaf_after(&self, form: u32, sequence: &str) -> Option<[f32; 3]> {
        let fixture = &self.list[*self.by_form.get(&form)?];
        let mechanism = &fixture.mechanism;
        let number = mechanism.sequence(sequence)?;
        let mut pose: Vec<NifTransform> = mechanism.skeleton.bones.iter().map(|b| b.rest).collect();
        mechanism.pose(&mut pose, number, mechanism.sequences[number].stop);
        let world = mechanism.skeleton.to_world(&pose);
        let leaves = mechanism.leaves();
        let parts = mechanism.bones.iter().zip(&mechanism.boxes).zip(leaves).filter(|(_, leaf)| *leaf);
        let centres: Vec<[f32; 3]> = parts
            .filter_map(|((bone, [low, high]), _)| {
                let bone = (*bone)?;
                let at = NifTransform::combine(&fixture.placement, &NifTransform::combine(&world[bone], &mechanism.unrest[bone]));
                (low[0] <= high[0]).then(|| at.apply_point(std::array::from_fn(|k| (low[k] + high[k]) / 2.0)))
            })
            .collect();
        let count = centres.len() as f32;
        (count > 0.0).then(|| std::array::from_fn(|k| centres.iter().map(|c| c[k]).sum::<f32>() / count))
    }

    /// Où en est la séquence en cours, de 0 à 1. `None` si rien ne bouge.
    pub fn progress(&self, form: u32) -> Option<f32> {
        let fixture = &self.list[*self.by_form.get(&form)?];
        let (number, now) = fixture.playing?;
        let Animation { start, stop, .. } = &fixture.mechanism.sequences[number];
        Some(((now - start) / (stop - start).max(1e-3)).clamp(0.0, 1.0))
    }

    /// Reprend une séquence en route, sans son bruit : une porte qu'on passe pendant qu'elle s'ouvre finit
    /// de s'ouvrir de l'autre côté.
    pub fn play_from(&mut self, form: u32, sequence: &str, progress: f32) {
        if !self.play(form, sequence) {
            return;
        }
        let fixture = &mut self.list[self.by_form[&form]];
        if let Some((number, now)) = &mut fixture.playing {
            let Animation { start, stop, .. } = &fixture.mechanism.sequences[*number];
            *now = start + (stop - start) * progress;
        }
    }

    /// Met une porte à un point de sa course, sans la jouer : elle suit sa jumelle, à qui le bruit revient.
    pub fn follow(&mut self, form: u32, sequence: &str, progress: f32, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let Some(&index) = self.by_form.get(&form) else { return };
        let fixture = &mut self.list[index];
        let Some(sequence) = fixture.mechanism.sequence(sequence) else { return };
        (fixture.playing, fixture.displaced) = (None, true);
        self.moving.retain(|&i| i != index);
        let Animation { start, stop, .. } = &fixture.mechanism.sequences[sequence];
        let now = start + (stop - start) * progress;
        fixture.mechanism.pose(&mut fixture.pose, sequence, now);
        fixture.mechanism.fade(&mut fixture.faded, sequence, now);
        fixture.apply(renderer, collision);
    }

    /// Les numéros de corps de ce qui s'ouvre dans une porte.
    pub fn leaf_bodies(&self, form: u32) -> Vec<u32> {
        let Some(&index) = self.by_form.get(&form) else { return Vec::new() };
        let fixture = &self.list[index];
        let leaves = fixture.mechanism.leaves();
        (fixture.handles..).zip(leaves).filter(|(_, leaf)| *leaf).map(|(body, _)| body).collect()
    }

    /// Remet une porte dans la pose du plugin, sans la jouer.
    pub fn rest(&mut self, form: u32, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let Some(&index) = self.by_form.get(&form) else { return };
        let fixture = &mut self.list[index];
        self.moving.retain(|&i| i != index);
        (fixture.playing, fixture.displaced) = (None, false);
        fixture.pose = fixture.mechanism.skeleton.bones.iter().map(|b| b.rest).collect();
        fixture.faded.fill(false);
        fixture.apply(renderer, collision);
    }

    /// A-t-elle des corps solides qui suivent ses nœuds ?
    pub fn is_solid(&self, form: u32) -> bool {
        self.by_form.get(&form).is_some_and(|&i| !self.list[i].solids.is_empty())
    }

    /// À quelle distance un rayon touche ce qui bouge dans une référence : le battant d'une porte.
    pub fn struck(
        &self,
        form: u32,
        eye: [f32; 3],
        forward: [f32; 3],
        reach: f32,
        collision: &CollisionWorld,
    ) -> Option<f32> {
        let fixture = &self.list[*self.by_form.get(&form)?];
        let hits = fixture.solids.iter().filter_map(|&(body, _)| collision.ray_body(body, eye, forward, reach));
        hits.min_by(f32::total_cmp)
    }

    /// La référence a-t-elle une séquence de ce nom ?
    pub fn has(&self, form: u32, sequence: &str) -> bool {
        self.by_form.get(&form).is_some_and(|&i| self.list[i].mechanism.sequence(sequence).is_some())
    }

    /// Fait avancer ce qui bouge, et rend les sons que les séquences demandent en chemin.
    pub fn advance(&mut self, dt: f32, renderer: &mut Renderer, collision: &mut CollisionWorld) -> Vec<Cue> {
        let mut cues = Vec::new();
        let list = &mut self.list;
        self.moving.retain(|&index| {
            let fixture = &mut list[index];
            let Some((number, before)) = fixture.playing else { return false };
            let mechanism = fixture.mechanism.clone();
            let sequence = &mechanism.sequences[number];
            let now = (before + dt).min(sequence.stop);
            for (time, key) in &sequence.text_keys {
                let due = *time < now && (*time > before || (before == sequence.start && *time <= before));
                if let Some(sound) = sound_of(key).filter(|_| due) {
                    cues.push(Cue {
                        sound: sound.to_string(),
                        position: fixture.placement.translation,
                        form: fixture.form,
                    });
                }
            }
            mechanism.pose(&mut fixture.pose, number, now);
            mechanism.fade(&mut fixture.faded, number, now);
            fixture.apply(renderer, collision);
            let running = now < sequence.stop;
            fixture.playing = running.then_some((number, now));
            running
        });
        self.glowing.retain(|&index| {
            let fixture = &mut list[index];
            let Some((sequence, elapsed)) = &mut fixture.lit else { return false };
            let lights = &fixture.mechanism.lights[*sequence];
            for (part, glow) in lights {
                renderer.light_body(fixture.handles + *part as u32, materials::animated(glow, *elapsed));
            }
            // Le cran d'après : la dernière valeur d'une lumière qui s'éteint a été posée.
            let running = lights.iter().any(|(_, glow)| !glow.is_over(*elapsed));
            *elapsed += dt;
            running
        });
        cues
    }
}

impl Fixture {
    /// Donne la main à la lumière d'une séquence. Les pièces qu'elle ne cite pas gardent la leur.
    fn kindle(&mut self, index: usize, sequence: usize, glowing: &mut Vec<usize>) {
        if self.mechanism.lights[sequence].is_empty() {
            return;
        }
        self.lit = Some((sequence, 0.0));
        if !glowing.contains(&index) {
            glowing.push(index);
        }
    }

    /// Reporte la pose courante sur ce qu'on voit et sur ce qui arrête le joueur.
    fn apply(&self, renderer: &mut Renderer, collision: &mut CollisionWorld) {
        let mechanism = &self.mechanism;
        let world = mechanism.skeleton.to_world(&self.pose);
        let hanging = self.turned.map(|_| mechanism.hanging());
        let placed = |bone: usize| {
            let moved = NifTransform::combine(&self.placement, &NifTransform::combine(&world[bone], &mechanism.unrest[bone]));
            match (&self.turned, &hanging) {
                (Some(turn), Some(hanging)) if hanging[bone] => NifTransform::combine(&moved, turn),
                _ => moved,
            }
        };
        for (part, (bone, &(centre, radius))) in mechanism.bones.iter().zip(&mechanism.spheres).enumerate() {
            let at = bone.map_or(self.placement, placed);
            if self.absent || self.faded[part] {
                let [x, y, z] = at.translation;
                super::props::vanish(renderer, self.handles + part as u32, [x, y, z, 1.0]);
                continue;
            }
            let sphere = (at.apply_point(centre), radius * at.scale.abs().max(1e-3));
            renderer.move_body(self.handles + part as u32, matrix(&at), sphere);
        }
        for &(body, bone) in &self.solids {
            let at = placed(bone);
            collision.shift(body, at.translation, at.rotation);
        }
    }
}

/// Le son qu'un repère de séquence demande, si c'en est un. Le jeu écrit `Sound:` ou `sound:`, et
/// laisse parfois traîner une fin de ligne.
fn sound_of(key: &str) -> Option<&str> {
    let (head, name) = key.split_once(':')?;
    let name = name.trim();
    (head.trim().eq_ignore_ascii_case("sound") && !name.is_empty()).then_some(name)
}

/// La matrice colonne par colonne qu'attend le renderer, comme `shaders::create_instance_raw`.
fn matrix(t: &NifTransform) -> [[f32; 4]; 4] {
    let column = |c: usize| {
        [t.rotation[0][c] * t.scale, t.rotation[1][c] * t.scale, t.rotation[2][c] * t.scale, 0.0]
    };
    let [x, y, z] = t.translation;
    [column(0), column(1), column(2), [x, y, z, 1.0]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sequence_key_names_its_sound() {
        assert_eq!(sound_of("Sound: DRSBathroomStallOpen"), Some("DRSBathroomStallOpen"));
        assert_eq!(sound_of("sound: DRSMetalOfficeSingle01Open\r\n"), Some("DRSMetalOfficeSingle01Open"));
        assert_eq!(sound_of("start"), None);
        assert_eq!(sound_of("Sound:"), None);
    }

    /// L'enseigne des Kings ne bouge pas : ses séquences l'allument et l'éteignent, rien de plus.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_kings_sign_is_lit_and_put_out_by_its_sequences() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = crate::formats::esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let sign = esm.forms_by_name["kingssign"];
        let sign = Mechanism::load(&vfs, &esm.base_objects[&sign].model).expect("l'enseigne se commande");
        let light = |name: &str| -> f32 {
            let sequence = sign.sequence(name).expect(name);
            let brightest = |glow: &Glow| (0..40).map(|i| glow.at(i as f32 * 0.25)).map(|(c, force)| c[0].max(c[1]).max(c[2]) * force).fold(0.0, f32::max);
            sign.lights[sequence].iter().map(|(_, glow)| brightest(glow)).sum()
        };
        println!("Left {} Right {}", light("Left"), light("Right"));
        assert!(light("Left").min(light("Right")) < 0.5 && light("Left").max(light("Right")) > 1.0);
    }

    /// Les portes doubles des passages du jeu s'ouvrent par leur milieu, chaque battant sur ses gonds, et
    /// leur modèle dessiné a autant de pièces que leur mécanisme en attend.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn double_doors_part_in_the_middle() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = crate::formats::esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let all = esm.references.iter().chain(esm.interiors.values().flat_map(|room| &room.references));
        let paths = passages(&esm, all);
        let mechanisms = load_mechanisms(&vfs, paths.iter(), &paths);
        let tints = crate::render::face::SkinTints::new(paths.iter().map(String::as_str));
        let mut count = HashMap::new();
        let mut sorted: Vec<_> = mechanisms.iter().collect();
        sorted.sort_by_key(|(path, _)| path.as_str());
        for (path, door) in sorted {
            println!("{:?} {path}", door.manner);
            *count.entry(std::mem::discriminant(&door.manner)).or_insert(0) += 1;
            let drawn = crate::render::face::read_model(&vfs, &esm, path, &tints).unwrap();
            assert_eq!(drawn.submeshes.len(), door.parts(), "{path}");
            let Some(sequence) = door.sequence(&swing(false, false, true)).filter(|_| door.manner == Manner::Double) else { continue };
            let (low, high) = door.leaf_box().unwrap();
            let (thin, wide) = leaves::axes(low, high);
            let mut pose: Vec<NifTransform> = door.skeleton.bones.iter().map(|b| b.rest).collect();
            door.pose(&mut pose, sequence, SWING);
            let world = door.skeleton.to_world(&pose);
            // Ouverte, rien ne reste dans le tiers du milieu, et les deux moitiés sont du même côté.
            let mut sides = [0.0f32; 2];
            for (part, _) in door.leaves().iter().enumerate().filter(|(_, leaf)| **leaf) {
                let (bone, [a, b]) = (door.bones[part].unwrap(), door.boxes[part]);
                if a[0] > b[0] {
                    continue;
                }
                let at = NifTransform::combine(&world[bone], &door.unrest[bone]).apply_point(std::array::from_fn(|k| (a[k] + b[k]) / 2.0));
                let share = (at[wide] - low[wide]) / (high[wide] - low[wide]);
                assert!(!(0.33..0.67).contains(&share), "{path} : une pièce reste au milieu ({share:.2})");
                let side = &mut sides[usize::from(share > 0.5)];
                *side = if side.abs() > at[thin].abs() { *side } else { at[thin] - (low[thin] + high[thin]) / 2.0 };
            }
            assert!(sides[0] * sides[1] > 0.0, "{path} : {sides:?}");
        }
        assert!(count[&std::mem::discriminant(&Manner::Double)] >= 14, "{}", count[&std::mem::discriminant(&Manner::Double)]);
    }

    /// Cueillir une plante lui ôte ses fruits, et les lui rendre la remet comme elle était.
    #[test]
    #[ignore]
    fn a_picked_plant_loses_its_fruit_and_grows_it_back() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for (path, picked, whole) in [
            (r"landscape\trees\nvbananayucca.nif", "Forward", "Backward"),
            (r"trees\nevada_agave\nv_nevadaagave01.nif", "Forward", "Backward"),
            (r"landscape\trees\nvhoneymesquite.nif", "Forward", "Backward"),
            (r"landscape\plants\nvpinto_fruited.nif", "Forward", "Backward"),
            (r"landscape\plants\maize_healthy01.nif", "Backward", "Forward"),
        ] {
            let plant = Mechanism::load(&vfs, path).expect(path);
            let shown = |name: &str| {
                let sequence = plant.sequence(name).expect(path);
                let end = plant.sequences[sequence].stop;
                let mut pose: Vec<NifTransform> = plant.skeleton.bones.iter().map(|b| b.rest).collect();
                let mut faded = vec![false; plant.parts()];
                plant.pose(&mut pose, sequence, end);
                plant.fade(&mut faded, sequence, end);
                let world = plant.skeleton.to_world(&pose);
                plant.bones.iter().zip(faded).filter(|(bone, faded)| !faded && bone.is_none_or(|b| world[b].scale > 0.01)).count()
            };
            println!("{path} : {} formes entière, {} cueillie", shown(whole), shown(picked));
            assert!(shown(picked) < shown(whole) && shown(picked) > 0, "{path}");
        }
    }

    /// Toutes les portes du jeu, ouvertes puis refermées : la séquence `Open` doit partir de la
    /// pose où la porte est dessinée, et `Close` l'y ramener. Un écart se verrait comme un sursaut.
    #[test]
    #[ignore]
    fn every_door_of_the_game_opens_from_its_rest_and_closes_back_to_it() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = crate::formats::esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let paths: std::collections::BTreeSet<String> = esm
            .base_objects
            .values()
            .filter(|b| &b.kind == b"DOOR")
            .map(|b| b.model.to_lowercase())
            .collect();
        let doors = load_mechanisms(&vfs, paths.iter(), &HashSet::new());
        assert!(doors.len() > 60, "{} portes animées", doors.len());
        let (mut opening, mut jumps, mut stuck) = (0, Vec::new(), Vec::new());
        for (path, door) in &doors {
            let (Some(open), Some(close)) = (door.sequence("Open"), door.sequence("Close")) else { continue };
            opening += 1;
            // De combien la pose déplace le point le plus mobile de la porte.
            let shift = |sequence: usize, time: f32| {
                let mut pose: Vec<NifTransform> = door.skeleton.bones.iter().map(|b| b.rest).collect();
                door.pose(&mut pose, sequence, time);
                let world = door.skeleton.to_world(&pose);
                door.bones.iter().zip(&door.spheres).filter_map(|(b, &(c, r))| {
                    let b = (*b)?;
                    let at = NifTransform::combine(&world[b], &door.unrest[b]);
                    Some((0..3).map(|a| {
                        let mut p = c;
                        p[a] += r;
                        let q = at.apply_point(p);
                        (0..3).map(|k| (q[k] - p[k]).powi(2)).sum::<f32>().sqrt()
                    }).fold(0.0f32, f32::max))
                }).fold(0.0f32, f32::max)
            };
            let start = shift(open, door.sequences[open].start);
            let back = shift(close, door.sequences[close].stop);
            if start > 3.0 || back > 3.0 {
                jumps.push(format!("{path} : {start:.1} au départ, {back:.1} au retour"));
            }
            if shift(open, door.sequences[open].stop) < 10.0 {
                stuck.push(path.clone());
            }
        }
        println!("{opening} portes, {} sursaut(s) : {jumps:#?}\nimmobiles : {stuck:#?}", jumps.len());
        assert!(jumps.len() * 20 <= opening, "trop de portes sursautent");
        assert!(stuck.len() * 20 <= opening, "trop de portes ne s'ouvrent pas");
    }
}
