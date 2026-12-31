//! Faire entrer quelqu'un dans un lieu où rien ne le prévoyait.
//!
//! Chaque lieu prépare à son chargement les corps de ses habitants, et de ceux que leurs horaires ou un
//! script peuvent y mener. Un compagnon, lui, va partout où va le joueur : 388 pièces et 13 petits mondes.
//! Lui garder un corps dans chacun coûterait des centaines de têtes et de tenues jamais vues. Il entre
//! donc à la porte : ses pièces se lisent alors, comme une nouvelle tenue, et il reste sur la liste.

use std::collections::HashSet;

use super::*;

impl Rigs {
    /// Retient le squelette de ces pièces de créature, lu une seule fois.
    fn enroll(&mut self, vfs: &VirtualFileSystem, skeleton: &str, models: &[String]) {
        let list = &mut self.list;
        let rank = *self.by_skeleton.entry(skeleton.to_lowercase()).or_insert_with(|| {
            Rig::creature(vfs, skeleton).map(|rig| {
                list.push(Arc::new(rig));
                list.len() - 1
            })
        });
        for model in models {
            self.of_model.entry(model.clone()).or_insert(rank);
        }
    }
}

impl Cast {
    /// Ce lieu a-t-il un corps pour lui ?
    pub fn knows(&self, reference: u32) -> bool {
        self.resident(reference).is_some()
    }

    /// Lui donne un corps ici, absent jusqu'à ce que la machine l'y voie. Rend `false` s'il n'en a pas,
    /// ou si la scène est pleine.
    pub fn admit(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        reference: &esm::Reference,
    ) -> bool {
        if self.knows(reference.form_id) {
            return true;
        }
        if self.crowd.people().len() >= self.capacity {
            eprintln!("[World] Plus de place pour {:08X} ici.", reference.form_id);
            return false;
        }
        let mut on_head = HashSet::new();
        let dressed = dress(vfs, contents, reference.base_id, &mut on_head);
        if dressed.models.is_empty() {
            return false;
        }
        if let Some(skeleton) = &dressed.skeleton {
            self.rigs.enroll(vfs, skeleton, &dressed.models);
        }
        let body = match self.wardrobe.iter().position(|known| *known == dressed.models) {
            Some(known) => known,
            None => self.sew(renderer, vfs, contents, None, dressed.models, &on_head),
        };
        if self.outfits[body].parts.is_empty() {
            return false;
        }
        let mut who = Person::new(reference.position, reference.rotation[2], reference.scale, body, reference.base_id);
        who.female = dressed.female;
        who.complexion = dressed.complexion;
        who.reference = reference.form_id;
        who.duties = day_of(contents, reference, &dressed.packages, |_| None, None);
        who.presence = people::Presence::Absent;
        let rig = &self.rigs.list[self.outfits[body].rig];
        let build = if rig.human { build_of(&who) } else { animator::Build::Male };
        self.animators.push((animator::Animator::new(&rig.moves, build, who.phase), who.yaw));
        self.complexions.push(crate::render::skin::Complexion::healthy());
        self.gazes.push(Gaze::default());
        self.sights.push(face::look::Sight::new(reference.form_id));
        self.poises.push(Poise::default());
        self.crowd.welcome(who);
        self.dirty = true;
        true
    }
}
