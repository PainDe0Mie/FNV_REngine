//! Ce que crient ceux qui se battent : l'événement, et qui peut le commenter.
//!
//! Le jeu range ces répliques dans des sujets à part (`Attack`, `Hit`, `Death`, `NormalToCombat`…), plus
//! de 800 en tout. La machine note ce qui arrive ; c'est l'application qui sait qui est à portée
//! d'oreille et si quelqu'un parle déjà.

use super::Machine;

/// Quelque chose qui ferait crier `who`. `about` est l'autre : celui qu'il attaque, qui l'a touché, ou
/// celui qui vient de tomber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cry {
    pub who: u32,
    pub topic: &'static str,
    pub about: u32,
}

/// Au-delà, personne n'écoute : les essais sans application ne relèvent jamais les cris.
const MOST: usize = 32;

impl Machine {
    pub(super) fn cry_out(&mut self, who: u32, topic: &'static str, about: u32) {
        if who != self.player_form && self.combat.cries.len() < MOST {
            self.combat.cries.push(Cry { who, topic, about });
        }
    }

    /// Ce qui a fait crier quelqu'un depuis la dernière image.
    pub fn take_cries(&mut self) -> Vec<Cry> {
        std::mem::take(&mut self.combat.cries)
    }

    /// Le sujet de ces cris, ou 0 si le plugin n'en a pas.
    pub fn cry_topic(&self, topic: &str) -> u32 {
        self.law.topics.get(topic).copied().unwrap_or(0)
    }

    /// Un des siens voit tomber `victim` en se battant contre le même ennemi.
    pub(super) fn mourn(&mut self, victim: u32, killer: u32) {
        let friend = self
            .fighters()
            .into_iter()
            .find(|&(who, foe)| who != victim && foe == killer && (self.cares_for(who, victim) || self.in_party(who) && self.in_party(victim)));
        if let Some((friend, _)) = friend {
            self.cry_out(friend, "DeathResponse", victim);
        }
    }

    /// `GetGroupMemberCount` : combien se battent aux côtés de `who`, lui compris.
    pub(super) fn comrades(&self, who: u32) -> f32 {
        let Some(foe) = self.combat_target(who) else { return 0.0 };
        self.fighters().iter().filter(|&&(_, target)| target == foe).count() as f32
    }

    /// `GetGroupTargetCount` : combien d'ennemis a le groupe de `who`.
    pub(super) fn foes(&self, who: u32) -> f32 {
        let Some(foe) = self.combat_target(who) else { return 0.0 };
        let fighters = self.fighters();
        let ours: Vec<u32> = fighters.iter().filter(|&&(_, target)| target == foe).map(|&(actor, _)| actor).collect();
        let others = fighters.iter().filter(|&&(actor, target)| actor != foe && ours.contains(&target));
        1.0 + others.count() as f32
    }

    /// `GetFriendHit` : le dernier coup reçu venait de quelqu'un qu'il ne combat pas.
    pub(super) fn hit_by_a_friend(&self, who: u32) -> bool {
        let Some(&by) = self.combat.hurt_by.get(&who) else { return false };
        by != 0 && by != who && self.combat_target(who) != Some(by) && !self.hostile_to(who, by)
    }

    /// `GetHitLocation` : le dernier membre touché.
    pub(super) fn hit_location(&self, who: u32) -> f32 {
        self.combat.touched.get(&who).copied().map_or(0.0, f32::from)
    }
}
