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

use std::collections::HashMap;
use std::sync::Arc;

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
    /// Les corps solides et le nœud de chacun.
    solids: Vec<(Option<usize>, CollisionMesh)>,
    /// La lumière que chaque séquence donne à ses sous-maillages, dans l'ordre des séquences.
    lights: Vec<Vec<(usize, Glow)>>,
    /// La séquence qui les anime sans qu'on la demande.
    ambient: Option<usize>,
    /// Inverse de la pose de repos de chaque nœud, en repère du fichier.
    unrest: Vec<NifTransform>,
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
            solids: model.solids,
            ambient: model.sequences.iter().position(idle).filter(|&s| !lights[s].is_empty()),
            lights,
            unrest: model.skeleton.rest_pose().iter().map(NifTransform::inverse).collect(),
            skeleton: model.skeleton,
            sequences: model.sequences,
        })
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

/// Lit d'un coup les mécanismes d'une série de modèles. Ceux qui ne bougent pas n'y figurent pas.
pub fn load_mechanisms<'a>(
    vfs: &VirtualFileSystem,
    paths: impl Iterator<Item = &'a String>,
) -> HashMap<String, Arc<Mechanism>> {
    use rayon::prelude::*;
    let paths: Vec<&String> = paths.collect();
    paths
        .into_par_iter()
        .filter_map(|path| Some((path.clone(), Arc::new(Mechanism::load(vfs, path)?))))
        .collect()
}

/// Les objets de base dont le modèle peut avoir des séquences à jouer.
pub fn may_move(contents: &EsmContents, base: u32) -> bool {
    contents
        .base_objects
        .get(&base)
        .is_some_and(|base| matches!(&base.kind, b"DOOR" | b"CONT" | b"ACTI" | b"TERM" | b"TACT" | b"FURN"))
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
        let placed = |bone: usize| {
            NifTransform::combine(&self.placement, &NifTransform::combine(&world[bone], &mechanism.unrest[bone]))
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
        let doors = load_mechanisms(&vfs, paths.iter());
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
