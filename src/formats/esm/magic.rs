//! Ce qui agit sur un corps : drogues, nourriture, capacités et aptitudes.
//!
//! Le jeu décrit tout cela avec les mêmes briques. Un effet de base (`MGEF`) dit **quoi** — soigner,
//! relever la Force, lancer un script. Un objet (`ALCH`) ou une capacité (`SPEL`) en cite plusieurs,
//! chacun avec sa force, sa durée et ses conditions (`EFID`, `EFIT`, `CTDA`). Une aptitude (`PERK`)
//! accorde des capacités, franchit des étapes de quête, ou change un calcul du moteur en l'un de ses
//! « points d'entrée ».
//!
//! Le tout tient dans un `Arc`, comme les serrures : la machine à scripts l'applique, et elle ne garde
//! pas de lien vers le plugin.

use std::collections::HashMap;

use super::dialogue::{parse_condition, Condition};
use super::{f32_at, i32_at, subrecord, subrecords, u32_at, u32_subrecord};

/// Un effet de base (`MGEF`). `DATA` fait 72 octets.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EffectKind {
    /// Le script lancé (`DATA`+8), pour l'archétype « script ».
    pub script: u32,
    /// `DATA`+64 : 0 change une caractéristique, 1 lance un script, 34 soigne à la stimpak.
    pub archetype: u32,
    /// La caractéristique touchée (`DATA`+68), ou −1.
    pub value: i32,
    /// Bit 1 des drapeaux : la valeur revient quand l'effet cesse. C'est ce qui distingue la Force
    /// du Buffout, prêtée pour quatre minutes, des points de vie d'un steak, acquis.
    pub recovers: bool,
    /// Bit 2 : l'effet retranche au lieu d'ajouter.
    pub harms: bool,
}

impl EffectKind {
    pub const SCRIPT: u32 = 1;
    pub const STIMPAK: u32 = 34;
    pub const RESTORE_LIMBS: u32 = 35;


    fn parse(body: &[u8]) -> Self {
        let Some(data) = subrecord(body, b"DATA").filter(|d| d.len() >= 72) else { return Self::default() };
        let flags = u32_at(data, 0);
        Self {
            script: u32_at(data, 8),
            archetype: u32_at(data, 64),
            value: i32_at(data, 68),
            recovers: flags & 2 != 0,
            harms: flags & 4 != 0,
        }
    }
}

/// Un effet tel qu'un objet ou une capacité le cite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dose {
    /// L'effet de base (`EFID`).
    pub kind: u32,
    /// Sa force : un total quand il est instantané, un montant par seconde quand il dure.
    pub magnitude: f32,
    /// Jusqu'où il porte autour de sa cible, en pieds.
    pub area: f32,
    /// En secondes.
    pub duration: f32,
    pub conditions: Vec<Condition>,
}

fn doses(body: &[u8]) -> Vec<Dose> {
    let mut out: Vec<Dose> = Vec::new();
    for (sig, data) in subrecords(body) {
        match sig {
            b"EFID" if data.len() >= 4 => out.push(Dose { kind: u32_at(data, 0), ..Default::default() }),
            b"EFIT" if data.len() >= 12 => {
                if let Some(dose) = out.last_mut() {
                    dose.magnitude = u32_at(data, 0) as f32;
                    dose.area = u32_at(data, 4) as f32;
                    dose.duration = u32_at(data, 8) as f32;
                }
            }
            b"CTDA" => {
                if let (Some(dose), Some(condition)) = (out.last_mut(), parse_condition(data)) {
                    dose.conditions.push(condition);
                }
            }
            _ => {}
        }
    }
    out
}

/// Ce qui se boit, se mange ou s'injecte (`ALCH`) : 189 dans `FalloutNV.esm`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Consumable {
    /// Bit 1 des drapeaux d'`ENIT` : de la nourriture, que la Survie rend plus efficace.
    pub food: bool,
    /// Bit 2 : un remède, que la Médecine rend plus efficace.
    pub medicine: bool,
    /// La capacité du manque qu'elle peut laisser (`ENIT`+8), ou 0, et la chance que ça arrive (`ENIT`+12).
    pub withdrawal: u32,
    pub addiction: f32,
    /// Le bruit de la prise (`ENIT`+16), ou 0.
    pub sound: u32,
    pub doses: Vec<Dose>,
}

/// Ce qu'une aptitude change, à un degré donné.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Une étape de quête franchie en la prenant.
    Stage { quest: u32, stage: u16 },
    /// Une capacité (`SPEL`) tant qu'on l'a.
    Ability(u32),
    /// Un calcul du moteur, sous conditions. Chaque groupe porte son numéro d'onglet : 0 pour qui a
    /// l'aptitude, 1 pour l'arme, 2 pour la cible.
    Point { point: u8, how: Maths, by: f32, conditions: Vec<(u8, Vec<Condition>)> },
}

/// Ce qu'un point d'entrée fait de la valeur qu'il reçoit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maths {
    Set,
    Add,
    Multiply,
}

/// La mécanique d'une aptitude ; son nom et son texte sont dans [`super::Perk`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PerkRules {
    pub is_trait: bool,
    pub ranks: u8,
    /// Ce qu'il faut pour la prendre, hors du niveau.
    pub requirements: Vec<Condition>,
    /// Les changements : le degré auquel chacun s'applique, à partir de 0, et sa priorité.
    ///
    /// Un degré ne s'ajoute pas au précédent, il le remplace : « Bon élève » vaut 1,1 puis 1,2 puis
    /// 1,3, « Dur à cuire » 3 puis 6.
    pub changes: Vec<(u8, u8, Change)>,
}

impl PerkRules {
    fn parse(body: &[u8]) -> Self {
        let mut out = Self::default();
        let mut entry: Option<(u8, u8, u8)> = None;
        let mut header = true;
        let mut tab = 0;
        for (sig, data) in subrecords(body) {
            match (sig, entry) {
                (b"PRKE", _) if data.len() >= 3 => entry = Some((data[0], data[1], data[2])),
                (b"PRKF", _) => entry = None,
                (b"DATA", None) if header => {
                    header = false;
                    out.is_trait = data.first().is_some_and(|&b| b != 0);
                    out.ranks = data.get(2).copied().unwrap_or(1);
                }
                (b"DATA", Some((kind, rank, priority))) => {
                    let change = match kind {
                        0 if data.len() >= 5 => Change::Stage { quest: u32_at(data, 0), stage: u16::from(data[4]) },
                        1 if data.len() >= 4 => Change::Ability(u32_at(data, 0)),
                        2 if data.len() >= 2 => {
                            let how = match data[1] {
                                1 => Maths::Set,
                                2 => Maths::Add,
                                3 => Maths::Multiply,
                                // 9 ajoute un choix à l'activation (« Dévorer ») : pas un calcul.
                                _ => {
                                    entry = None;
                                    continue;
                                }
                            };
                            Change::Point { point: data[0], how, by: 0.0, conditions: Vec::new() }
                        }
                        _ => continue,
                    };
                    out.changes.push((rank, priority, change));
                }
                (b"PRKC", Some(_)) => tab = data.first().copied().unwrap_or(0),
                (b"EPFD", Some((2, ..))) if data.len() == 4 => {
                    if let Some((.., Change::Point { by, .. })) = out.changes.last_mut() {
                        *by = f32_at(data, 0);
                    }
                }
                (b"CTDA", None) => out.requirements.extend(parse_condition(data)),
                (b"CTDA", Some((2, ..))) => {
                    if let (Some((.., Change::Point { conditions, .. })), Some(condition)) =
                        (out.changes.last_mut(), parse_condition(data))
                    {
                        match conditions.last_mut() {
                            Some((at, group)) if *at == tab => group.push(condition),
                            _ => conditions.push((tab, vec![condition])),
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Tout ce qui agit sur un corps, par FormID.
#[derive(Debug, Default, Clone)]
pub struct Magic {
    pub kinds: HashMap<u32, EffectKind>,
    pub consumables: HashMap<u32, Consumable>,
    /// Les effets de chaque capacité (`SPEL`) et de chaque enchantement (`ENCH`).
    pub spells: HashMap<u32, Vec<Dose>>,
    /// L'enchantement que porte chaque vêtement (`ARMO.EITM`) : la combinaison anti-radiations.
    pub worn: HashMap<u32, u32>,
    /// La capacité que chaque eau exerce sur qui la boit (`WATR.XNAM`).
    pub waters: HashMap<u32, u32>,
    pub perks: HashMap<u32, PerkRules>,
    /// Les livres de compétence, et la caractéristique que chacun relève. `BOOK.DATA`+1 compte les
    /// compétences à partir de zéro, dans l'ordre des caractéristiques 32 et suivantes ; 255 pour un
    /// livre ordinaire.
    pub books: HashMap<u32, u32>,
    /// La compétence de chaque arme (`WEAP.DNAM`+104) : 41 pour le 9 mm, 34 pour le pistolet laser.
    pub weapon_skills: HashMap<u32, u32>,
    /// Le genre de chaque créature (`CREA.DATA`+0) : 0 animal, 1 animal mutant, 2 insecte…
    pub creature_types: HashMap<u32, u8>,
    /// Ce qui peut luire sur un corps (`EFSH`).
    pub auras: HashMap<u32, super::auras::Aura>,
}

impl Magic {
    /// Garde d'un record ce qui se rapporte au corps, s'il y en a.
    pub(super) fn read(&mut self, sig: &[u8], form: u32, body: &[u8]) {
        match sig {
            b"MGEF" => _ = self.kinds.insert(form, EffectKind::parse(body)),
            b"EFSH" => self.auras.extend(super::auras::Aura::parse(body).map(|aura| (form, aura))),
            b"SPEL" | b"ENCH" => _ = self.spells.insert(form, doses(body)),
            b"ARMO" => match u32_subrecord(body, b"EITM") {
                Some(enchantment) if enchantment != 0 => _ = self.worn.insert(form, enchantment),
                _ => _ = self.worn.remove(&form),
            },
            b"WATR" => {
                if let Some(drunk) = u32_subrecord(body, b"XNAM").filter(|&spell| spell != 0) {
                    self.waters.insert(form, drunk);
                }
            }
            b"PERK" => _ = self.perks.insert(form, PerkRules::parse(body)),
            b"ALCH" => {
                let enit = subrecord(body, b"ENIT").unwrap_or_default();
                let flags = enit.get(4).copied().unwrap_or(0);
                let consumable = Consumable {
                    food: flags & 2 != 0,
                    medicine: flags & 4 != 0,
                    withdrawal: if enit.len() >= 16 { u32_at(enit, 8) } else { 0 },
                    addiction: if enit.len() >= 16 { f32_at(enit, 12) } else { 0.0 },
                    sound: if enit.len() >= 20 { u32_at(enit, 16) } else { 0 },
                    doses: doses(body),
                };
                self.consumables.insert(form, consumable);
            }
            b"BOOK" => {
                let skill = subrecord(body, b"DATA").and_then(|d| d.get(1)).copied().unwrap_or(255);
                if skill < 14 {
                    self.books.insert(form, 32 + u32::from(skill));
                }
            }
            b"WEAP" => {
                if let Some(data) = subrecord(body, b"DNAM").filter(|d| d.len() >= 108) {
                    self.weapon_skills.insert(form, u32_at(data, 104));
                }
            }
            b"CREA" => {
                if let Some(&kind) = subrecord(body, b"DATA").and_then(|d| d.first()) {
                    self.creature_types.insert(form, kind);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(sig: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&sig[..], &(data.len() as u16).to_le_bytes(), data].concat()
    }

    /// « Bon élève », en deux degrés : l'en-tête, une exigence, puis deux entrées dont la seconde a
    /// une condition sur l'arme.
    #[test]
    fn a_perk_keeps_requirements_apart_from_entry_conditions() {
        let condition = |function: u32| {
            let mut data = vec![0u8; 28];
            data[8..12].copy_from_slice(&function.to_le_bytes());
            sub(b"CTDA", &data)
        };
        let body = [
            sub(b"DATA", &[0, 2, 2, 1, 0]),
            condition(495),
            sub(b"PRKE", &[2, 0, 0]),
            sub(b"DATA", &[9, 3, 1]),
            sub(b"EPFT", &[1]),
            sub(b"EPFD", &1.1f32.to_le_bytes()),
            sub(b"PRKF", &[]),
            sub(b"PRKE", &[2, 1, 0]),
            sub(b"DATA", &[9, 3, 1]),
            sub(b"PRKC", &[1]),
            condition(109),
            sub(b"EPFD", &1.2f32.to_le_bytes()),
            sub(b"PRKF", &[]),
        ]
        .concat();
        let rules = PerkRules::parse(&body);
        assert_eq!((rules.ranks, rules.is_trait), (2, false));
        assert_eq!(rules.requirements.len(), 1);
        assert_eq!(rules.changes.len(), 2);
        let Change::Point { point: 9, how: Maths::Multiply, by, conditions } = &rules.changes[1].2 else { panic!() };
        assert_eq!(*by, 1.2);
        assert_eq!((conditions[0].0, conditions[0].1[0].function), (1, 109));
    }

    #[test]
    fn each_dose_keeps_its_own_conditions() {
        let effect = |force: u32, time: u32| [force.to_le_bytes(), [0; 4], time.to_le_bytes(), [0; 4], [0; 4]].concat();
        let body = [
            sub(b"ENIT", &[&[0u8; 4][..], &[5, 0, 0, 0], &[0; 8], &0x77u32.to_le_bytes()].concat()),
            sub(b"EFID", &10u32.to_le_bytes()),
            sub(b"EFIT", &effect(30, 0)),
            sub(b"CTDA", &[0; 28]),
            sub(b"EFID", &11u32.to_le_bytes()),
            sub(b"EFIT", &effect(5, 6)),
        ]
        .concat();
        let mut magic = Magic::default();
        magic.read(b"ALCH", 1, &body);
        let stimpak = &magic.consumables[&1];
        assert!(stimpak.medicine && !stimpak.food);
        assert_eq!(stimpak.sound, 0x77);
        assert_eq!((stimpak.doses[0].magnitude, stimpak.doses[0].conditions.len()), (30.0, 1));
        assert_eq!((stimpak.doses[1].duration, stimpak.doses[1].conditions.len()), (6.0, 0));
    }
}
