//! Changer quelqu'un de tenue en cours de partie.
//!
//! Les corps se préparent au chargement, une fois par modèle. Un script qui rhabille quelqu'un
//! (`Ref.EquipItem`, 137 appels dans le jeu et ses extensions), ou le joueur qui dépouille un mort,
//! demande des pièces que personne ne portait peut-être : elles se lisent alors, puis rejoignent le
//! catalogue de la scène comme les autres. Une tenue déjà vue ne se relit pas.
//!
//! La statue posée au loin garde l'ancienne tenue : elle est instanciée avec celles des autres. On ne la
//! voit qu'au-delà de [`people::STAGE_RADIUS`].

use std::collections::HashSet;

use super::*;
use crate::render::bust;
use crate::render::face::ALERT;

/// Ce qui entoure le nom d'un visage dans le modèle de son écran : `nvsecuritronyesmanscreen01.nif`.
const SCREEN: [&str; 2] = ["nvsecuritron", "screen01.nif"];

/// Le visage que montre ce modèle, si c'est l'écran d'un Securitron : sa place dans le chemin.
fn screen_face(model: &str) -> Option<std::ops::Range<usize>> {
    let model = model.to_ascii_lowercase();
    let end = model.rfind(SCREEN[1])?;
    let start = model[..end].rfind(SCREEN[0])? + SCREEN[0].len();
    (start < end).then_some(start..end)
}

/// Le même écran, avec un autre visage et une autre humeur. Le jeu n'a de modèle que pour le visage
/// calme ; l'autre n'est qu'une image, et sa clé le dit.
fn screen_model(model: &str, face: &str, alert: bool) -> String {
    let Some(at) = screen_face(model) else { return model.to_string() };
    let mood = if alert { ALERT } else { "" };
    format!("{}{}{}{mood}", &model[..at.start], face.to_ascii_lowercase(), SCREEN[1])
}

impl Cast {
    /// Habille `reference` de `worn`, et dit s'il est d'ici.
    pub fn redress(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        reference: u32,
        worn: &[u32],
    ) -> bool {
        let Some(person) = self.resident(reference) else { return false };
        let who = &self.crowd.people()[person];
        let (before, base) = (who.body, contents.bases.get(&reference).copied().unwrap_or(0));
        // Une créature ne change que d'écran : elle reprend le sien quand la partie chargée ne l'a pas changé.
        let screened = self.wardrobe[before].iter().any(|model| screen_face(model).is_some());
        let Some(actor) = contents.resolved_actor(base).filter(|a| screened || contents.races.contains_key(&a.race)) else { return true };
        let mut on_head = HashSet::new();
        let dressed = dress_in(contents, &actor, base, worn, &mut on_head);
        if self.wardrobe[before] == dressed.models {
            return true;
        }
        let body = match self.wardrobe.iter().position(|known| *known == dressed.models) {
            Some(known) => known,
            None => self.sew(renderer, vfs, contents, Some(before), dressed.models, &on_head),
        };
        let complexion = face::complexion(vfs, contents, face::face_owner(&actor, base));
        self.crowd.dress(person, body, complexion);
        self.dirty = true;
        true
    }

    /// Change le visage qu'un Securitron porte à l'écran, et dit s'il est d'ici. Une créature qui n'a pas
    /// d'écran reste telle quelle.
    pub fn show_screen(
        &mut self, renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &esm::EsmContents, reference: u32, face: &str, alert: bool,
    ) -> bool {
        let Some(person) = self.resident(reference) else { return false };
        let who = &self.crowd.people()[person];
        let (before, complexion) = (who.body, who.complexion);
        let mut models = self.wardrobe[before].clone();
        let Some(screen) = models.iter_mut().find(|model| screen_face(model).is_some()) else { return true };
        let Some(rank) = self.rigs.rank_of(screen) else { return true };
        *screen = screen_model(screen, face, alert);
        self.rigs.of_model.insert(screen.clone(), Some(rank));
        if self.wardrobe[before] == models {
            return true;
        }
        let body = match self.wardrobe.iter().position(|known| *known == models) {
            Some(known) => known,
            None => self.sew(renderer, vfs, contents, Some(before), models, &HashSet::new()),
        };
        self.crowd.dress(person, body, complexion);
        self.dirty = true;
        true
    }

    /// Ajoute une tenue au catalogue, à la mesure de celle qu'elle remplace ou de ses propres pièces.
    pub(super) fn sew(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        before: Option<usize>,
        models: Vec<String>,
        on_head: &HashSet<String>,
    ) -> usize {
        let started = std::time::Instant::now();
        let new: Vec<&String> = models.iter().filter(|m| !self.by_model.contains_key(*m)).collect();
        let tints = face::SkinTints::new(new.iter().map(|m| m.as_str()));
        let read = new.len();
        for key in new {
            let pieces = self.read_pieces(renderer, vfs, contents, key, on_head.contains(key), &tints);
            self.by_model.insert(key.clone(), pieces);
        }
        let (caps, parts): (Vec<usize>, Vec<usize>) =
            models.iter().flat_map(|m| &self.by_model[m]).copied().partition(|&part| self.parts[part].cap);
        let rig = parts.first().map_or(0, |&part| self.parts[part].rig);
        let (center, radius, fade_to, fade_band) = match before.map(|before| &self.outfits[before]) {
            Some(old) => (old.center, old.radius, old.fade_to, old.fade_band),
            None => {
                let (center, radius) = self.measure(&parts);
                (center, radius, f32::INFINITY, crate::render::LOD_FADE_BAND)
            }
        };
        self.outfits.push(Outfit { rig, parts, caps, center, radius, fade_to, fade_band });
        self.crowd.learn_body(rig, self.rigs.list[rig].bulk);
        self.wardrobe.push(models);
        println!("[World] Une tenue de plus, {read} modèle(s) lu(s) en {:.0?}.", started.elapsed());
        self.outfits.len() - 1
    }

    /// La sphère qui entoure ces morceaux dans leur posture d'origine, avec de quoi lever un bras.
    fn measure(&self, parts: &[usize]) -> ([f32; 3], f32) {
        let (mut min, mut max) = ([0.0f32; 3], [0.0f32; 3]);
        for vertex in parts.iter().flat_map(|&part| &self.parts[part].vertices) {
            for a in 0..3 {
                min[a] = min[a].min(vertex.position[a]);
                max[a] = max[a].max(vertex.position[a]);
            }
        }
        let reach = (0..3).map(|a| ((max[a] - min[a]) * 0.5).powi(2)).sum::<f32>().sqrt();
        (std::array::from_fn(|a| (min[a] + max[a]) * 0.5), (reach * 1.25).max(1.0))
    }

    fn read_pieces(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        key: &str,
        on_head: bool,
        tints: &face::SkinTints,
    ) -> Vec<usize> {
        let mut model = match face::read_model(vfs, contents, key, tints) {
            Ok(model) => model,
            Err(e) => {
                eprintln!("[World] Pièce de tenue illisible ({e}) : {key}");
                return Vec::new();
            }
        };
        // Une créature dont le squelette n'a pas pu être lu ne monte pas en scène.
        let Some(rank) = self.rigs.rank_of(key) else { return Vec::new() };
        let rig = &self.rigs.list[rank];
        let rest = living_shapes(rig, &model, on_head, true, &tints.motion, key);
        match on_head {
            true => rig.attach(&mut model, HEAD_BONE, rig.idle.start),
            false => rig.pose(&mut model, rig.idle.start, true),
        };
        let mut mine = Vec::new();
        for shape in rest {
            let sub = &model.submeshes[shape.sub];
            if sub.indices.is_empty() || sub.material.diffuse.is_none() {
                continue;
            }
            mine.push(self.parts.len());
            self.faces.parts.push(shape.morphs);
            self.parts.push(Part {
                rig: rank,
                positions: shape.positions,
                normals: shape.normals,
                vertices: build_vertices_swaying(sub, Sway::None),
                indices: sub.indices.clone(),
                hold: shape.hold,
                texture: bust::texture(renderer, vfs, contents, sub.material.diffuse.as_deref()),
                two_sided: sub.material.two_sided,
                alpha_threshold: arsenal::threshold(&sub.material),
                flags: material_flags(&sub.material),
                bare: face::awaits_complexion(key, &sub.material),
                opacity: material_opacity(&sub.material),
                emissive: material_emissive(&sub.material),
                sections: shape.sections,
                cap: shape.cap,
            });
        }
        mine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_changes_face_and_mood() {
        let police = r"Creatures\NVSecuritron\NVSecuritronPoliceScreen01.NIF";
        let yes_man = screen_model(police, "YesMan", false);
        assert_eq!(yes_man, r"Creatures\NVSecuritron\NVSecuritronyesmanscreen01.nif");
        let angry = screen_model(&yes_man, "Infantry", true);
        assert_eq!(angry, format!(r"Creatures\NVSecuritron\NVSecuritroninfantryscreen01.nif{ALERT}"));
        assert_eq!(screen_model(&angry, "Infantry", false), r"Creatures\NVSecuritron\NVSecuritroninfantryscreen01.nif");
        assert_eq!(screen_face(r"Creatures\NVSecuritron\NVSecuritron.nif"), None);
        assert_eq!(screen_face(r"Creatures\Gecko\Gecko.nif"), None);
    }
}
