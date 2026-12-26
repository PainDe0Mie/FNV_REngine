//! Ce que la machine sait des personnages : les conditions de dialogue et d'IA, les répliques à
//! jouer, les volumes de déclenchement, les meubles, et les boîtes à boutons.
//!
//! C'est tout ce qu'il faut au début du jeu. Le réveil chez Doc Mitchell n'est pas une
//! cinématique : c'est la quête `VCG01`, trente-trois étapes enchaînées par des minuteries, des
//! `SayTo` de Doc, deux volumes de déclenchement (le testeur d'énergie, la porte), un canapé où
//! s'asseoir et un dialogue à choix — le test psychologique, qui oriente les compétences.
//! Rien de ce qui suit n'est propre à cette quête : ce sont les mécanismes du jeu entier, que la
//! quête se trouve être la première à exercer.
//!
//! Les conditions (`CTDA`) désignent la fonction du moteur par un numéro, et non par un nom
//! comme le font les scripts. Les numéros tenus ici sont ceux qui comptent, mesurés sur les
//! 59 664 conditions des répliques : `GetIsID` 72 (31 %), `GetIsVoiceType` 427 (28 %),
//! `GetQuestVariable` 79 (13 %), `GetInFaction` 71 (6 %), `GetGlobalValue` 74 (5 %), puis les
//! fonctions de quête. Ensemble, elles couvrent plus de 90 % des conditions. Un numéro inconnu
//! rend 0 et se signale une fois, comme une fonction de script non tenue.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::formats::esm::dialogue::{self, Condition, Operand, RunOn};
use crate::formats::esm::gestures::Gestures;
use crate::formats::esm::EsmContents;
use crate::game::people::SeatKind;

use super::super::func::Func;
use super::super::link::{Code, Linker, Routine, Step};
use super::super::parse::{self, Event};
use super::{Context, Effect, Machine, Value};

/// Le FormID de l'objet de base du joueur (`NPC_` 0x07).
const PLAYER_BASE: u32 = 0x07;

/// Un écran de création du personnage, que la quête du réveil ouvre l'un après l'autre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    /// `GetPlayerName` : le nom.
    Name,
    /// `ShowRaceMenu` : le visage, dans le miroir de Doc.
    Race,
    /// `ShowLoveTesterMenuParams` : le S.P.E.C.I.A.L., au testeur d'énergie.
    Special,
    /// `SetTagSkills` : les trois compétences marquées.
    TagSkills,
    /// `ShowTraitMenu` : les traits.
    Traits,
}

impl Menu {
    /// Le numéro du menu, tel que les blocs `begin MenuMode 1036` le citent.
    pub fn code(self) -> u32 {
        match self {
            Menu::Name => 1051,
            Menu::Race => 1036,
            Menu::Special => 1057,
            Menu::TagSkills => 1037,
            Menu::Traits => 1076,
        }
    }
}

/// Le code du menu des messages à boutons.
const MESSAGE_MENU: &str = "1001";

/// Ce que les conditions demandent d'un personnage.
#[derive(Debug, Clone, Default)]
pub struct ActorFacts {
    pub(super) stats: Option<crate::formats::esm::ActorStats>,
    pub(super) creature: bool,
    pub can_talk: bool,
    pub(super) essential: bool,
    pub(super) aggression: u8,
    pub female: bool,
    pub voice: u32,
    /// Celles de sa fiche ; `Machine::ranks_of` y ajoute ce que les scripts ont changé.
    pub(super) factions: Vec<(u32, i8)>,
    pub race: u32,
    pub class: u32,
    /// Son karma, hérité de son patron avec le reste de ses traits, et celui de sa propre fiche.
    pub(super) karma: f32,
    pub(super) own_karma: f32,
    /// À qui il prête main-forte : 0 personne, 1 ses alliés, 2 ses amis aussi.
    pub(super) assistance: u8,
    pub(super) confidence: u8,
    /// Le seuil de dégâts de ce qu'il porte, voir `EsmContents::worn_threshold`.
    pub(super) threshold: f32,
    /// Son inventaire, listes comprises, et ce qu'il y a de tenues et d'armes, une fois tiré au sort.
    pub(super) inventory: Vec<u32>,
    pub(super) closet: Vec<u32>,
    pub(super) weapons: Vec<u32>,
}

/// L'état propre au dialogue et aux personnages.
#[derive(Default)]
pub(in super::super) struct Talk {
    /// Par objet de base, déjà résolu à travers ses patrons.
    actors: HashMap<u32, ActorFacts>,
    /// L'objet de base de chaque référence posée.
    refs: HashMap<u32, u32>,
    pub(super) form_lists: super::lists::FormLists,
    /// (script, index `SLSD`) -> rang de la variable dans la routine liée.
    var_slots: HashMap<(u32, u32), u16>,
    /// Le script de chaque objet de base, pour les personnages qu'aucune instance ne porte.
    pub(super) object_scripts: HashMap<u32, u32>,
    /// Les globales que les scripts manipulent, par FormID, avec leur rang dans la machine ;
    /// les autres, figées à leur valeur du plugin.
    global_rank: HashMap<u32, usize>,
    global_fixed: HashMap<u32, f32>,
    /// Les messages à boutons.
    pub(in super::super) boxes: HashSet<u32>,
    /// Le bouton choisi, par porteur du script qui a ouvert la boîte : `GetButtonPressed` le
    /// rend une fois, puis revient à -1.
    pub(in super::super) buttons: HashMap<u32, usize>,
    /// Le meuble qu'occupe chaque personnage.
    furniture: HashMap<u32, u32>,
    /// Le sujet des émissions de radio.
    pub(super) radio_hello: u32,
    /// Celui qui parle en ce moment, ou 0.
    talking: u32,
    /// Le code des répliques, par (réplique, fin ?).
    pub(in super::super) info_scripts: HashMap<(u32, bool), Arc<Vec<Step>>>,
    pub(in super::super) terminal_scripts: HashMap<(u32, usize), Arc<Vec<Step>>>,
    /// Les noms qui filtrent un bloc — `begin OnTriggerEnter player` — résolus en FormID.
    filters: HashMap<String, u32>,
    /// Le paquet d'IA que suit chaque personnage, tel que le moteur l'a choisi.
    pub(super) packages: HashMap<u32, u32>,
    /// Qui se tient dans quel volume, pour distinguer l'entrée du séjour.
    inside: HashSet<(u32, u32)>,
    /// Les lieux que le joueur a portés sur sa carte.
    charted: HashSet<u32>,
    /// Les numéros de condition non tenus, déjà signalés.
    announced: HashSet<u16>,
}

impl Talk {
    pub(super) fn karma_of_base(&self, base: u32) -> f32 {
        self.actors.get(&base).map_or(0.0, |facts| facts.karma)
    }

    pub(super) fn factions_of_base(&self, base: u32) -> Vec<(u32, i8)> {
        self.actors.get(&base).map(|facts| facts.factions.clone()).unwrap_or_default()
    }

    pub(in super::super) fn load(
        esm: &EsmContents,
        routines: &HashMap<u32, Arc<Routine>>,
        global_names: &[String],
        player: u32,
    ) -> Talk {
        let actors = esm
            .actors
            .keys()
            .filter_map(|&base| {
                let actor = esm.resolved_actor(base)?;
                let threshold = esm.worn_threshold(&actor, base);
                let closet = esm.closet(&actor, base);
                let unrolled = actor.inventory.iter().flat_map(|&item| esm.unroll_item(item, base));
                let weapons = unrolled.filter(|item| esm.weapons.contains_key(item)).collect();
                Some((
                    base,
                    ActorFacts {
                        stats: actor.stats,
                        creature: actor.creature,
                        can_talk: !actor.creature || actor.allow_pc_dialogue,
                        essential: actor.essential,
                        aggression: actor.aggression,
                        female: actor.female,
                        voice: actor.voice,
                        factions: actor.factions,
                        race: actor.race,
                        class: actor.class,
                        karma: actor.karma,
                        own_karma: esm.actors[&base].karma,
                        assistance: actor.assistance,
                        confidence: actor.confidence,
                        threshold,
                        inventory: actor.inventory,
                        closet,
                        weapons,
                    },
                ))
            })
            .collect();

        let mut var_slots = HashMap::new();
        for (&script, source) in &esm.scripts {
            let Some(routine) = routines.get(&script) else { continue };
            for (&index, name) in source.indices.iter().zip(&source.variables) {
                if let Some(slot) = routine.variables.iter().position(|v| v.name.eq_ignore_ascii_case(name)) {
                    var_slots.insert((script, index), slot as u16);
                }
            }
        }

        let mut global_rank = HashMap::new();
        for (rank, name) in global_names.iter().enumerate() {
            if let Some(&form) = esm.forms_by_name.get(&name.to_lowercase()) {
                global_rank.insert(form, rank);
            }
        }
        let global_fixed = esm
            .globals
            .iter()
            .filter_map(|(name, &value)| Some((*esm.forms_by_name.get(name)?, value)))
            .filter(|(form, _)| !global_rank.contains_key(form))
            .collect();

        let mut filters = HashMap::new();
        for routine in routines.values() {
            for block in &routine.blocks {
                let Some(name) = block.filter.first().map(|f| f.to_lowercase()) else { continue };
                let form = match name.as_str() {
                    "player" | "playerref" => Some(player),
                    _ => esm.forms_by_name.get(&name).copied(),
                };
                if let Some(form) = form {
                    filters.insert(name, form);
                }
            }
        }

        Talk {
            actors,
            refs: esm.bases.clone(),
            form_lists: super::lists::FormLists::new(&esm.form_lists),
            var_slots,
            object_scripts: esm.object_scripts.clone(),
            global_rank,
            global_fixed,
            boxes: esm.message_boxes.keys().copied().collect(),
            filters,
            packages: HashMap::new(),
            radio_hello: esm.forms_by_name.get("radiohello").copied().unwrap_or(0),
            ..Default::default()
        }
    }

    /// Le bloc répond-il à ce déclencheur ? Un bloc sans filtre répond à tous.
    pub(super) fn passes(&self, filter: &[String], who: u32) -> bool {
        match filter.first() {
            None => true,
            Some(name) => self.filters.get(&name.to_lowercase()) == Some(&who),
        }
    }
}

/// Lie le code de toutes les répliques, avec le lieur des scripts : les globales qu'elles
/// citent doivent recevoir les mêmes rangs que partout ailleurs.
///
/// 23 247 répliques, mais seules celles qui portent du code coûtent quelque chose.
pub(in super::super) fn link_infos(linker: &mut Linker, esm: &EsmContents) -> HashMap<(u32, bool), Arc<Vec<Step>>> {
    let mut out = HashMap::new();
    for (&id, info) in &esm.infos {
        linker.asker = id;
        for (end, source) in [(false, &info.begin), (true, &info.end)] {
            if source.trim().is_empty() {
                continue;
            }
            let Ok(body) = parse::parse_fragment(source) else { continue };
            out.insert((id, end), Arc::new(linker.link_fragment(&body, &[])));
        }
    }
    out
}

/// Le code que choisir une entrée de terminal exécute, par objet de base et rang d'entrée.
pub(in super::super) fn link_terminals(linker: &mut Linker, esm: &EsmContents) -> HashMap<(u32, usize), Arc<Vec<Step>>> {
    let mut out = HashMap::new();
    for (&id, terminal) in &esm.terminals {
        linker.asker = id;
        for (rank, entry) in terminal.entries.iter().enumerate() {
            if entry.script.trim().is_empty() {
                continue;
            }
            let Ok(body) = parse::parse_fragment(&entry.script) else { continue };
            out.insert((id, rank), Arc::new(linker.link_fragment(&body, &[])));
        }
    }
    out
}

/// Le numéro d'une caractéristique (`ActorValue`), tel que les conditions l'écrivent et que les
/// scripts le nomment : `Player.GetActorValue Intelligence` et la condition `GetActorValue 9`
/// désignent la même chose.
///
/// La numérotation est celle du moteur : cinq valeurs d'IA, les sept S.P.E.C.I.A.L. de 5 à 11,
/// puis à partir de 32 les compétences, dans l'ordre alphabétique anglais de Fallout 3 — d'où
/// `BigGuns` à 33, que New Vegas a retirée sans renuméroter, et `SmallGuns` à 41, devenue
/// `Guns`.
pub fn actor_value_code(name: &str) -> Option<u32> {
    let code = match name.trim().to_lowercase().trim_start_matches("av") {
        "strength" => 5,
        "perception" => 6,
        "endurance" => 7,
        "charisma" => 8,
        "intelligence" => 9,
        "agility" => 10,
        "luck" => 11,
        "actionpoints" => 12,
        "carryweight" => 13,
        "health" => 16,
        "critchance" => 14,
        "meleedamage" => 17,
        "damageresistance" | "damageresist" => 18,
        "poisonresist" | "poisonresistance" => 19,
        "radresist" | "radresistance" => 20,
        "speedmult" | "speedmultiplier" => 21,
        "fatigue" => 22,
        "karma" => 23,
        "experience" | "xp" => 24,
        "barter" => 32,
        "bigguns" => 33,
        "energyweapons" => 34,
        "explosives" => 35,
        "lockpick" => 36,
        "medicine" => 37,
        "meleeweapons" | "melee" => 38,
        "repair" => 39,
        "science" => 40,
        "guns" | "smallguns" => 41,
        "sneak" => 42,
        "speech" => 43,
        "survival" | "throwing" => 44,
        "unarmed" => 45,
        "ignorecrippledlimbs" => 72,
        "dehydration" => 73,
        "hunger" => 74,
        "sleepdeprevation" => 75,
        "perceptioncondition" => 25,
        "endurancecondition" => 26,
        "leftattackcondition" => 27,
        "rightattackcondition" => 28,
        "leftmobilitycondition" => 29,
        "rightmobilitycondition" => 30,
        "braincondition" => 31,
        "radiationrads" => 54,
        "damagethreshold" => 76,
        // `Variable01` à `Variable10` : des cases à la disposition des scripts.
        name => match name.strip_prefix("variable").and_then(|rank| rank.parse::<u32>().ok()) {
            Some(rank @ 1..=10) => 61 + rank,
            _ => return None,
        },
    };
    Some(code)
}

/// Ce que fait quelqu'un à qui l'on cherche un geste.
#[derive(Debug, Clone, Copy, Default)]
pub struct Situation {
    /// L'émotion de la phrase qu'il dit, ou rien s'il se tait.
    pub emotion: Option<u32>,
    pub seat: Option<SeatKind>,
    /// Le dernier geste qu'il a fait.
    pub last: u32,
}

/// Un coup que le V.A.T.S. va porter, tel que l'arbre des gestes l'interroge.
#[derive(Debug, Clone, Copy, Default)]
pub struct Swing {
    pub weapon: u32,
    pub target: u32,
    /// La hauteur du membre visé au-dessus des pieds de la cible.
    pub height: f32,
    pub fatal: bool,
    /// Le geste du coup précédent.
    pub last: u32,
}

impl Situation {
    fn answer(&self, condition: &Condition) -> Option<f32> {
        /// Le numéro du menu de dialogue, tel que `MenuMode` le connaît.
        const DIALOGUE_MENU: u32 = 1009;
        let talking = self.emotion.is_some();
        let of = |held: bool| Some(if held { 1.0 } else { 0.0 });
        let a = condition.params[0];
        match condition.function {
            // MenuMode : celui qui parle au joueur, menu ouvert ou non.
            36 => of(talking && a == DIALOGUE_MENU),
            // GetCurrentAIPackage : 6, il dialogue. IsTalking.
            110 => Some(if talking { 6.0 } else { 0.0 }),
            141 => of(talking),
            // GetHitLocation : personne ne vient de le toucher.
            391 => Some(-1.0),
            // GetCurrentAIProcedure : 4, il converse ; 12, il vaque.
            143 => Some(if talking { 4.0 } else { 12.0 }),
            // GetDialogueEmotion.
            435 => Some(self.emotion.unwrap_or(0) as f32),
            // GetSitting : 3, assis pour de bon. GetFurnitureMarkerID : par où il s'est assis.
            // GetSleeping : 3, endormi. Un dormeur n'est pas assis.
            159 => Some(if self.seat.is_some_and(|s| !s.is_bed()) { 3.0 } else { 0.0 }),
            49 => Some(if self.seat.is_some_and(SeatKind::is_bed) { 3.0 } else { 0.0 }),
            160 => Some(self.seat.map_or(0.0, |seat| f32::from(seat.marker()))),
            // IsMoving, IsWeaponOut : on ne cherche un geste qu'à qui est immobile, mains vides.
            25 | 101 => Some(0.0),
            451 => of(self.last == a),
            _ => None,
        }
    }
}

impl Machine {
    // --- Ce que le jeu demande à la machine ----------------------------------------------------

    /// Les conditions tiennent-elles pour ce locuteur, parlant à cette cible ?
    pub fn holds(&mut self, conditions: &[Condition], subject: u32, target: u32) -> bool {
        let results: Vec<(bool, bool)> =
            conditions.iter().map(|c| (self.check(c, subject, target), c.or)).collect();
        dialogue::combine(results)
    }

    /// Descend l'arbre des gestes du jeu pour quelqu'un, dans la situation où il est.
    ///
    /// L'arbre interroge la situation par des fonctions que nulle réplique n'emploie : l'émotion de
    /// la phrase, la sorte de siège, le dernier geste fait. Celles que nous ne tenons pas valent 0,
    /// sans le signaler : ce sont des cas particuliers — une armure assistée, une bière à la main —
    /// et l'arbre finit toujours par le cas général.
    pub fn natural_idle(&mut self, gestures: &Gestures, branch: u32, who: u32, target: u32, at: Situation) -> Option<u32> {
        self.search_idle(gestures, branch, who, target, &mut |_, c| at.answer(c))
    }

    /// Le geste d'un coup du V.A.T.S. : bas ou au corps, propre à l'arme, et jamais deux fois le même
    /// de suite. `roll` tire de 0 à 1.
    pub fn vats_swing(&mut self, gestures: &Gestures, blow: &Swing, roll: &mut dyn FnMut() -> f32) -> Option<u32> {
        /// `VATSMeleeAttacks`, la branche de tous ces gestes.
        const ATTACKS: u32 = 0x1ea38;
        self.search_idle(gestures, ATTACKS, self.player_form, blow.target, &mut |machine, c| {
            let [a, b] = c.params;
            let of = |held: bool| Some(if held { 1.0 } else { 0.0 });
            let listed = |list: u32, form: u32| of(machine.talk.form_lists.contains(list, form));
            match c.function {
                77 => Some((roll() * 100.0).floor()),
                108 => Some(machine.weapon_specs.get(&blow.weapon).map_or(1.0, |s| f32::from(s.0) + 1.0)),
                // GetVATSMode : 4, les attaques se jouent.
                224 => Some(4.0),
                // GetTargetHeight : la hauteur visée, depuis les pieds de la cible.
                235 => Some(blow.height),
                399 => listed(a, blow.weapon),
                451 => of(blow.last == a),
                408 => match a {
                    3 => listed(b, machine.base_of(blow.target)),
                    11 => of(blow.fatal),
                    _ => Some(0.0),
                },
                _ => None,
            }
        })
    }

    pub(super) fn search_idle(
        &mut self, gestures: &Gestures, branch: u32, who: u32, target: u32,
        answer: &mut dyn FnMut(&Machine, &Condition) -> Option<f32>,
    ) -> Option<u32> {
        gestures.choose(branch, &mut |conditions| {
            let results: Vec<(bool, bool)> = conditions
                .iter()
                .map(|c| {
                    let value = answer(self, c).or_else(|| self.measure(c, who, target)).unwrap_or(0.0);
                    (self.compare(c, value), c.or)
                })
                .collect();
            dialogue::combine(results)
        })
    }

    /// La pose que prend `who` en perdant conscience : voir [`Gestures::limp`].
    pub fn limp_idle<'a>(&mut self, gestures: &'a Gestures, who: u32, folder: &str) -> Option<&'a str> {
        gestures.limp(folder, &mut |conditions| self.holds_strictly(conditions, who, 0))
    }

    /// Comme [`Machine::holds`], sauf qu'une fonction que le moteur ne tient pas fait échouer sa
    /// condition au lieu de valoir 0. Pour les aptitudes : `SprayAndPray` divise les dégâts par
    /// quatre, et un 0 rendu à tort l'appliquerait à tout le monde.
    pub(super) fn holds_strictly(&mut self, conditions: &[Condition], subject: u32, target: u32) -> bool {
        self.holds_for_limb(conditions, subject, target, None)
    }

    pub(super) fn holds_for_limb(&mut self, conditions: &[Condition], subject: u32, target: u32, limb: Option<u8>) -> bool {
        let results: Vec<(bool, bool)> = conditions
            .iter()
            .map(|c| {
                // GetVATSValue, sélecteur 5 : valeur d'acteur du membre visé.
                // Sans visée, elle reste inconnue, y compris dans un test « égal à zéro ».
                let value = match (c.function, c.params) {
                    (408, [5, wanted]) if c.run_on == RunOn::Subject => limb.map(|v| if u32::from(v) == wanted { 1. } else { 0. }),
                    _ => self.measure(c, subject, target),
                };
                (value.is_some_and(|v| self.compare(c, v)), c.or)
            })
            .collect();
        dialogue::combine(results)
    }

    /// Lance le code d'une réplique, dans le contexte de son locuteur.
    pub fn run_info(&mut self, info: u32, end: bool, speaker: u32) {
        let Some(steps) = self.talk.info_scripts.get(&(info, end)).cloned() else { return };
        self.run_fragment(&steps, speaker);
    }

    /// Ce que le joueur connaît de la carte.
    pub fn chart(&mut self, known: &HashSet<u32>) {
        if self.talk.charted.len() != known.len() {
            self.talk.charted = known.clone();
        }
    }

    /// Lance une ligne de script tapée à la console, comme le jeu d'origine : `ArcadeREF.EquipItem X`.
    pub fn run_line(&mut self, esm: &EsmContents, line: &str) -> Result<(), String> {
        let body = parse::parse_fragment(line).map_err(|e| format!("{e:?}"))?;
        let mut linker = Linker::new(esm).resume(&self.global_names);
        let steps = linker.link_fragment(&body, &[]);
        let more = linker.globals().into_iter().skip(self.global_names.len());
        for (name, value) in more.collect::<Vec<_>>() {
            self.global_names.push(name);
            self.globals.push(value);
        }
        self.run_fragment(&steps, self.player_form);
        Ok(())
    }

    /// Lance le code d'une entrée de terminal, au nom du terminal `on`.
    pub fn run_terminal(&mut self, terminal: u32, rank: usize, on: u32) {
        let Some(steps) = self.talk.terminal_scripts.get(&(terminal, rank)).cloned() else { return };
        self.run_fragment(&steps, on);
    }

    /// Le joueur a choisi un bouton dans la boîte qu'a ouverte le script de `owner`.
    ///
    /// La boîte est un menu : 44 scripts lisent leur bouton dans un `begin MenuMode 1001`, dont le
    /// satellite d'Old World Blues et la porte de la Ligne de partage. Les 158 autres l'attendent
    /// dans leur `GameMode`, où il reste à prendre.
    pub fn answer(&mut self, owner: u32, button: usize) {
        self.talk.buttons.insert(owner, button);
        self.menu_mode(owner, MESSAGE_MENU, self.player_form);
    }

    /// Fait tourner le bloc `begin MenuMode` d'un script pour ce menu, s'il en a un.
    pub(super) fn menu_mode(&mut self, form: u32, code: &str, action: u32) {
        let script = self.script_of(form).or_else(|| self.talk.object_scripts.get(&self.base_of(form)).copied());
        let Some(routine) = script.and_then(|s| self.routines.get(&s).cloned()) else { return };
        for block in routine.handlers(&Event::MenuMode) {
            if block.filter.first().is_none_or(|f| f.as_str() == code) {
                self.run_body(form, routine.clone(), &block.body, action);
            }
        }
    }

    pub fn set_talking(&mut self, who: u32) {
        self.talk.talking = who;
    }

    /// Le moteur a choisi le paquet que suit un personnage : `GetIsCurrentPackage` le lit.
    ///
    /// Les blocs `OnPackageEnd`, `OnPackageChange` et `OnPackageStart` partent dans cet ordre, chacun
    /// avec le paquet qui le concerne.
    pub fn set_package(&mut self, who: u32, package: u32) {
        let before = self.talk.packages.insert(who, package);
        if before == Some(package) {
            return;
        }
        // Le premier paquet qu'on lui connaît n'en remplace aucun : le jeu vient de se charger, et ce qu'il
        // faisait déjà n'est pas à refaire. Un ordre, lui, commence toujours.
        match before.filter(|&p| p != 0) {
            Some(before) => {
                self.fire_matching(who, Event::OnPackageEnd, before, who);
                self.fire_matching(who, Event::OnPackageChange, before, who);
            }
            None if self.order_of(who) == Some(package) => {}
            None => return,
        }
        self.fire_matching(who, Event::OnPackageStart, package, who);
    }

    /// `who` s'assoit sur `furniture`, ou se relève s'il vaut 0.
    pub fn sit(&mut self, who: u32, furniture: u32) {
        match furniture {
            0 => self.talk.furniture.remove(&who),
            _ => self.talk.furniture.insert(who, furniture),
        };
    }

    pub fn furniture_of(&self, who: u32) -> u32 {
        self.talk.furniture.get(&who).copied().unwrap_or(0)
    }

    pub fn quest_running(&self, quest: u32) -> bool {
        self.quests.get(&quest).is_some_and(|q| q.running)
    }

    /// Tire l'un de ceux-là au sort.
    pub fn draw(&mut self, among: &[u32]) -> Option<u32> {
        match among {
            [] => None,
            &[one] => Some(one),
            _ => Some(among[self.rng.draw() as usize % among.len()]),
        }
    }

    /// Un tirage au sort, sur cent.
    pub fn percent(&mut self) -> f32 {
        self.rng.percent()
    }

    /// Le paquet que suit un personnage, ou 0.
    pub fn package_of(&self, who: u32) -> u32 {
        self.talk.packages.get(&who).copied().unwrap_or(0)
    }

    /// L'un des deux tient l'autre pour un ennemi.
    pub fn at_odds(&self, a: u32, b: u32) -> bool {
        self.hostile_to(a, b) || self.hostile_to(b, a)
    }

    pub fn player_form(&self) -> u32 {
        self.player_form
    }

    pub fn said(&self, info: u32) -> bool {
        self.player.said.contains(&info)
    }

    /// La réplique est dite. `speaker` vaut 0 quand elle ne compte pas comme une conversation.
    pub fn mark_said(&mut self, info: u32, speaker: u32) {
        self.player.said.insert(info);
        if speaker != 0 {
            self.player.talked.insert(speaker);
        }
    }

    /// Les variables d'une quête, par nom, avec leur valeur : ce que le moteur lit du test
    /// psychologique de Doc pour proposer les compétences à marquer.
    pub fn quest_variables(&self, quest: u32) -> Vec<(String, f32)> {
        let Some(routine) = self.script_of(quest).and_then(|s| self.routines.get(&s)) else { return Vec::new() };
        let cells = self.memory.get(&quest);
        routine
            .variables
            .iter()
            .enumerate()
            .map(|(slot, v)| (v.name.clone(), cells.and_then(|c| c.get(slot)).map_or(0.0, |v| v.number())))
            .collect()
    }

    /// Les compétences que le joueur marque, par numéro de caractéristique.
    pub fn tag_skills(&mut self, skills: Vec<u32>) {
        self.player.tags = skills;
    }

    /// Les traits du joueur, par FormID de `PERK`, chacun au rang 1. Remplace les traits
    /// précédents, et laisse les aptitudes gagnées depuis.
    pub fn set_traits(&mut self, traits: Vec<u32>) {
        let magic = self.body.magic.clone();
        self.player.perks.retain(|perk, _| magic.perks.get(perk).is_some_and(|p| !p.is_trait));
        self.player.perks.extend(traits.into_iter().map(|t| (t, 1)));
        self.refresh_body();
    }

    /// Le sexe et l'ethnie que le joueur s'est choisis au Reflectron.
    pub fn set_appearance(&mut self, female: bool, race: u32) {
        self.player.female = female;
        self.player.race = race;
    }

    /// L'ethnie d'un personnage ; celle du joueur s'il en a choisi une.
    fn race_of(&self, form: u32) -> u32 {
        match form == self.player_form && self.player.race != 0 {
            true => self.player.race,
            false => self.facts_of(form).map_or(0, |f| f.race),
        }
    }

    /// Recopie une caractéristique du joueur, par son numéro : la fiche du personnage est
    /// tenue ailleurs, les scripts lisent celle-ci.
    pub fn set_actor_value(&mut self, code: u32, value: f32) {
        self.player.values.insert(code, value);
    }

    
/// Ce que l'on sait d'un personnage, par sa référence.
    pub fn facts_of(&self, form: u32) -> Option<&ActorFacts> {
        self.talk.actors.get(&self.base_of(form))
    }

    /// L'objet de base d'une référence.
    pub fn base_of(&self, form: u32) -> u32 {
        if form == self.player_form {
            return PLAYER_BASE;
        }
        self.instance(form)
            .map(|i| i.base)
            .or_else(|| self.talk.refs.get(&form).copied())
            .or_else(|| self.stray(form).map(|stray| stray.item))
            .unwrap_or(0)
    }

    /// Un menu vient de se refermer : les blocs `begin MenuMode <code>` des quêtes en cours
    /// tournent. C'est ainsi que `VCG01` apprend que le joueur a quitté le miroir de Doc.
    pub fn menu_closed(&mut self, menu: Menu) {
        let code = menu.code().to_string();
        let quests: Vec<u32> = self.quests.iter().filter(|(_, q)| q.running).map(|(&f, _)| f).collect();
        for quest in quests {
            self.menu_mode(quest, &code, 0);
        }
    }

    /// Teste les volumes de déclenchement contre ceux qui bougent : le joueur et les
    /// personnages, chacun par sa référence et sa position.
    ///
    /// Trois événements, comme dans le jeu : `OnTriggerEnter` à l'entrée, `OnTrigger` à chaque
    /// image passée dedans, `OnTriggerLeave` à la sortie. Le filtre d'un bloc —
    /// `begin OnTriggerEnter player` — dit qui le déclenche.
    pub fn triggers(&mut self, occupants: &[(u32, [f32; 3])]) {
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            let Some((primitive, yaw)) = instance.primitive else { continue };
            let (form, center) = (instance.form, instance.position);
            if !instance.awake || !self.objects.get(&form).is_some_and(|o| o.enabled && !o.deleted) {
                continue;
            }
            for &(who, position) in occupants {
                let inside = primitive.contains(center, yaw, position);
                let was = self.talk.inside.contains(&(form, who));
                if inside && !was {
                    self.talk.inside.insert((form, who));
                    self.fire_filtered(form, Event::OnTriggerEnter, who);
                }
                if inside {
                    self.fire_filtered(form, Event::OnTrigger, who);
                }
                if !inside && was {
                    self.talk.inside.remove(&(form, who));
                    self.fire_filtered(form, Event::OnTriggerLeave, who);
                }
            }
        }
    }

    // --- Rouages ---------------------------------------------------------------------------

    /// `speaker` a fini de dire ce sujet hors du menu de dialogue : son bloc `begin SayToDone`
    /// enchaîne. 308 blocs attendent ce signal, dont la narration d'Old World Blues, où chaque
    /// image du diaporama appelle la suivante.
    pub fn has_spoken(&mut self, speaker: u32, topic: u32) {
        self.fire_filtered(speaker, Event::SayToDone, topic);
    }

    pub(super) fn fire_filtered(&mut self, form: u32, event: Event, who: u32) -> bool {
        self.fire_matching(form, event, who, who)
    }

    /// Tire les blocs de l'événement dont le filtre désigne `filter`, avec `action` pour
    /// référence d'action. Les deux ne se confondent pas toujours : le filtre d'un `OnHitWith`
    /// est l'arme, mais c'est le tireur que le bloc voit comme `GetActionRef`.
    pub(super) fn fire_matching(&mut self, form: u32, event: Event, filter: u32, action: u32) -> bool {
        let script = self.script_of(form)
            .or_else(|| self.talk.object_scripts.get(&self.base_of(form)).copied());
        let Some(routine) = script.and_then(|s| self.routines.get(&s).cloned()) else {
            return false;
        };
        let mut answered = false;
        for block in routine.handlers(&event) {
            if self.talk.passes(&block.filter, filter) {
                self.run_body(form, routine.clone(), &block.body, action);
                answered = true;
            }
        }
        answered
    }

    /// Fait tourner un bloc sans toucher à l'horloge du script : un `OnTrigger` tiré à chaque
    /// image ne doit pas faire croire au bloc `GameMode` du même script qu'aucun temps n'a passé.
    pub(super) fn run_body(&mut self, form: u32, routine: Arc<Routine>, body: &[Step], action: u32) {
        self.budget = self.budget.max(10_000);
        let mut slots = self.memory.remove(&form).unwrap_or_default();
        slots.resize(routine.variables.len().max(slots.len()), Value::ZERO);
        let context = Context { self_ref: form, action, slots, elapsed: self.now.delta, routine };
        self.execute_body(body, context);
    }

    fn run_fragment(&mut self, steps: &[Step], owner: u32) {
        let routine = self
            .script_of(owner)
            .or_else(|| self.talk.object_scripts.get(&self.base_of(owner)).copied())
            .and_then(|s| self.routines.get(&s).cloned())
            .unwrap_or_else(|| Arc::new(Routine { name: String::new(), variables: Vec::new(), blocks: Vec::new() }));
        self.run_body(owner, routine, steps, 0);
    }

    fn female(&self, form: u32) -> bool {
        match form == self.player_form {
            true => self.player.female,
            false => self.facts_of(form).is_some_and(|f| f.female),
        }
    }

    /// La variable de rang `index` (au sens `SLSD`) du script que porte `owner`.
    fn indexed_variable(&self, owner: u32, index: u32) -> f32 {
        let script = self
            .script_of(owner)
            .or_else(|| self.talk.object_scripts.get(&self.base_of(owner)).copied())
            .or_else(|| self.talk.object_scripts.get(&owner).copied());
        let Some(slot) = script.and_then(|s| self.talk.var_slots.get(&(s, index))) else { return 0.0 };
        self.memory
            .get(&owner)
            .and_then(|cells| cells.get(*slot as usize))
            .map_or(0.0, |v| v.number())
    }

    pub(super) fn global_value(&self, form: u32) -> f32 {
        // `GameHour` et `GameDaysPassed` : l'horloge du moteur, pas la valeur figée du plugin.
        match form {
            0x38 => return self.now.hour,
            0x39 => return self.now.days,
            _ => {}
        }
        match self.talk.global_rank.get(&form) {
            Some(&rank) => self.globals.get(rank).copied().unwrap_or(0.0),
            None => self.talk.global_fixed.get(&form).copied().unwrap_or(0.0),
        }
    }

    /// Évalue une condition. Une fonction que le moteur ne tient pas vaut 0, et se signale une fois.
    fn check(&mut self, condition: &Condition, subject: u32, target: u32) -> bool {
        let value = self.measure(condition, subject, target).unwrap_or_else(|| {
            let other = condition.function;
            if self.talk.announced.insert(other) {
                eprintln!("[Dialogue] Condition n° {other} non tenue — rend 0.");
                self.missing.push(format!("condition n° {other}"));
            }
            0.0
        });
        self.compare(condition, value)
    }

    fn compare(&self, condition: &Condition, value: f32) -> bool {
        let right = match condition.operand {
            Operand::Number(n) => n,
            Operand::Global(form) => self.global_value(form),
        };
        condition.compare.holds(value, right)
    }

    /// L'arme dont parle une condition : celle qu'on désigne, ou celle que tient le joueur.
    fn weapon_of(&self, who: u32) -> u32 {
        if who == self.player_form { self.player.weapon } else { who }
    }

    /// Ce que vaut une condition et si elle tient, pour les essais.
    #[cfg(test)]
    pub(crate) fn weigh(&mut self, condition: &Condition, subject: u32, target: u32) -> (Option<f32>, bool) {
        (self.measure(condition, subject, target), self.check(condition, subject, target))
    }

    /// La valeur de la fonction d'une condition, ou `None` si le moteur ne la tient pas.
    fn measure(&mut self, condition: &Condition, subject: u32, target: u32) -> Option<f32> {
        let who = match condition.run_on {
            RunOn::Subject => self.voice_behind(subject),
            RunOn::Target => target,
            RunOn::Reference(form) => form,
            RunOn::CombatTarget | RunOn::LinkedReference => 0,
        };
        let [a, b] = condition.params;
        let of = |held: bool| if held { 1.0 } else { 0.0 };
        let quest = |m: &Machine| m.quests.get(&a).cloned().unwrap_or_default();
        let value = match condition.function {
            // GetIsID, GetIsReference.
            72 => of(self.base_of(who) == a),
            // GetLevel, GetPermanentActorValue.
            80 => match who == self.player_form {
                true => self.combat.level as f32,
                false => self.facts_of(who).and_then(|f| f.stats).map_or(1.0, |s| self.actor_level(&s) as f32),
            },
            495 => match who == self.player_form {
                true => self.permanent(a),
                false => 5.0,
            },
            // IsHardcore.
            586 => of(self.player.hardcore),
            // IsInInterior.
            300 => of(self.is_indoors(who)),
            // GetInWorldspace, GetHasNote.
            310 => of(self.is_in_world(who, a)),
            382 => of(self.player.notes.contains(&a)),
            // GetWeaponAnimType, GetWeaponSkillType, GetEquippedWeaponInList : de l'arme qu'on
            // désigne, ou de celle que tient le joueur.
            108 => self.weapon_kind(who),
            109 => of(self.body.magic.weapon_skills.get(&self.weapon_of(who)) == Some(&a)),
            372 => of(self.talk.form_lists.contains(a, self.weapon_of(who))),
            // GetIsCreatureType.
            438 => of(self.body.magic.creature_types.get(&self.base_of(who)).is_some_and(|&t| u32::from(t) == a)),
            // GetEquipped : un objet, ou l'un de ceux d'une liste.
            182 if who == self.player_form => {
                let held = |item: u32| item == a || self.talk.form_lists.contains(a, item);
                of(held(self.player.weapon) || self.player.worn.iter().any(|&item| held(item)))
            }
            136 => of(who == a),
            // GetIsVoiceType : une voix, ou une liste de voix.
            427 => {
                let voice = self.facts_of(who).map_or(0, |f| f.voice);
                of(voice != 0 && (voice == a || self.talk.form_lists.contains(a, voice)))
            }
            // GetQuestVariable, GetScriptVariable.
            79 | 53 => self.indexed_variable(a, b),
            // Même état pour les conditions de dialogue et le langage des scripts.
            14 if super::limbs::LIMBS.contains(&a) => self.limb(who, a),
            277 if super::limbs::LIMBS.contains(&a) => 100.,
            14 | 277 if a == 16 => self.health_value(who, condition.function == 277),
            14 | 277 if a == 23 => self.karma_of(who),
            14 | 277 => match who == self.player_form {
                true if condition.function == 277 => self.permanent(a),
                true => self.player_value(a),
                false => self.own_value(who, a, condition.function == 277).unwrap_or(5.0),
            },
            // GetInFaction, GetFactionRank.
            71 => of(self.in_faction(who, a)),
            73 => self.rank_in(who, a).map_or(-1.0, f32::from),
            // GetReputation, GetReputationThreshold : 1 581 répliques et paquets en dépendent.
            573 => self.reputation_value(a, b),
            575 => self.reputation_threshold(a, b),
            // GetDistance, GetCurrentTime, GetDayOfWeek : 88 paquets regardent l'heure de plus près
            // que leur horaire ne le permet, et 103 la distance d'une référence.
            1 => self.distance_to(who, a).unwrap_or(1.0e9),
            18 => self.now.hour,
            170 => (self.now.days as i32 % 7) as f32,
            // GetIsCreature, GetIsClass, IsInCombat.
            64 => of(self.facts_of(who).is_some_and(|f| f.creature)),
            68 => of(self.facts_of(who).is_some_and(|f| f.class == a)),
            289 => of(self.in_combat(who)),
            // GetDeadCount : 288 répliques attendent la mort de quelqu'un, dont tout Primm.
            84 => self.dead_count(a),
            // GetInSameCell, IsPlayerInRegion.
            32 => of(self.same_cell(who, a)),
            117 | 612 => of(self.player_in_region(a)),
            // GetSitting, GetSleeping, GetCurrentAIPackage.
            159 => self.seated(who, false),
            49 => self.seated(who, true),
            110 => self.package_kind(who),
            // GetIsAlerted, IsWeaponOut.
            91 => of(self.in_combat(who)),
            // GetDestroyed, GetRestrained, GetPlayerTeammate.
            203 => of(self.is_destroyed(who)),
            471 => self.destruction_stage(who),
            244 => of(self.is_restrained(who)),
            454 => of(self.is_teammate(who)),
            // HasMagicEffect, IsSpellTarget.
            214 => of(self.under_effect(who, Some(a), None)),
            223 => of(self.under_effect(who, None, Some(a))),
            // GetFactionRelation, GetActorFactionPlayerEnemy.
            450 => self.faction_relation(who, a),
            460 => of(self.faction_relation(who, self.player_form) == 1.0),
            // GetLocked, GetLockLevel.
            5 => of(self.lock_of(who).is_some()),
            // GetPos, dont l'argument est la lettre de l'axe.
            6 => self.where_is(who).and_then(|at| at.get(a.wrapping_sub(u32::from(b'X')) as usize).copied()).unwrap_or(0.0),
            // GetMapMarkerVisible : 2, on peut s'y rendre.
            492 => if self.talk.charted.contains(&who) { 2.0 } else { 0.0 },
            65 => self.lock_of(who).map_or(0.0, |lock| f32::from(lock.level)),
            // Exists : la référence est là.
            415 => of(self.is_present(who)),
            // IsMoving, IsPCSleeping, IsPS3, IsXBox : non.
            175 | 309 => 0.0,
            // IsPS3 et IsWin32 : le premier tutoriel choisit ainsi entre les touches et la manette.
            523 => 0.0,
            524 => 1.0,
            // IsOwner : à qui est cette chose. `owner_of` ne nomme personne quand c'est au joueur, ou à
            // personne ; un script l'a alors donnée.
            278 => of(self.belongs_to(who, a)),
            // IsPlayerMovingIntoNewSpace : le jeu charge sans jamais s'arrêter.
            358 => 0.0,
            // GetCauseOfDeath : -1, personne ne l'a retenue.
            397 => -1.0,
            // GetDetected.
            45 => of(self.detects(who, a)),
            // IsSneaking.
            286 => of(self.is_sneaking(who)),
            74 => self.global_value(a),
            // Les quêtes.
            56 => of(quest(self).running),
            546 => of(quest(self).completed),
            58 => f32::from(quest(self).stage),
            59 => of(quest(self).stages_done.contains(&(b as u16))),
            420 => of(quest(self).objectives_completed.contains(&(b as i32))),
            421 => of(quest(self).objectives_displayed.contains(&(b as i32))),
            // GetItemCount : seul le joueur a un sac.
            47 => match who == self.player_form {
                true => self.player.inventory.get(&a).copied().unwrap_or(0) as f32,
                false => 0.0,
            },
            // GetIsSex, GetPCIsSex : 0 homme, 1 femme.
            70 => of(self.female(who) == (a == 1)),
            // GetIsRace, GetPCIsRace.
            69 => of(self.race_of(who) == a),
            130 => of(self.race_of(self.player_form) == a),
            131 => of(self.player.female == (a == 1)),
            // GetInCell.
            67 => of(self.place_of(who) == Some(a)),
            // GetInCellParam : la même question sur une référence nommée.
            230 => of(self.place_of(b) == Some(a)),
            35 => of(!self.is_enabled(who)),
            // GetTalkedToPC, IsTalking.
            50 => of(self.player.talked.contains(&who)),
            141 => of(self.talk.talking != 0 && self.talk.talking == who),
            // GetIsCurrentPackage.
            161 => of(self.talk.packages.get(&who) == Some(&a)),
            // IsCurrentFurnitureRef, IsCurrentFurnitureObj.
            162 => of(self.furniture_of(who) == a && a != 0),
            163 => of(self.base_of(self.furniture_of(who)) == a && a != 0),
            77 => self.rng.percent(),
            // HasPerk : le rang de l'aptitude, que seul le joueur a pour l'instant.
            449 => match who == self.player_form {
                true => self.player.perks.get(&a).copied().map_or(0.0, f32::from),
                false => 0.0,
            },
            46 => of(self.is_dead(who)),
            // GetHitLocation, GetFriendHit, GetGroupMemberCount, GetGroupTargetCount : ce que crient les combattants.
            391 => self.hit_location(who),
            288 => of(self.hit_by_a_friend(who)),
            416 => self.comrades(who),
            417 => self.foes(who),
            // IsCombatTarget, IsEssential, GetPlayerTeammateCount.
            515 => of(self.combat_target(who) == Some(a)),
            354 => of(self.is_essential(who)),
            455 => self.ledger.teammates.len() as f32,
            // GetFactionRankDifference : le grade de l'un moins celui de l'autre.
            60 => {
                let rank = |who| self.rank_in(who, a).map_or(-1.0, f32::from);
                rank(who) - rank(b)
            }
            // GetIsAlignment : bon, neutre, mauvais, très bon, très mauvais.
            474 => of([1, 0, -1, 2, -2].get(a as usize) == Some(&super::alignment(self.karma_of(who)))),
            // GetOpenState : 1 ouverte, 3 fermée.
            157 => if self.is_open(who) { 1.0 } else { 3.0 },
            // GetPCEnemyofFaction.
            197 => of(self.law.record.enemies.contains_key(&a)),
            // GetUnconscious, GetKnockedState.
            242 => of(self.is_unconscious(who)),
            107 => of(self.is_down(who)),
            431 => self.health_fraction(who),
            365 | 182 | 430 => 0.0,
            _ => return None,
        };
        Some(value)
    }

    /// Les fonctions de script du dialogue, de l'IA et de la création du personnage.
    pub(super) fn call_talk(
        &mut self,
        func: Func,
        on: u32,
        values: &[Value],
        raw: &[Code],
        _context: &mut Context,
    ) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let word = |i: usize| match raw.get(i) {
            Some(Code::Word(w)) | Some(Code::Text(w)) => w.to_ascii_lowercase(),
            _ => String::new(),
        };
        match func {
            Func::Say => self.effects.push(Effect::Say { speaker: on, topic: form(0), target: 0 }),
            Func::SayTo => self.effects.push(Effect::Say { speaker: on, target: form(0), topic: form(1) }),
            Func::StartConversation => {
                self.effects.push(Effect::Converse { speaker: self.voice_behind(on), target: form(0), topic: form(1) })
            }
            // Les paquets imposés aux habitants passent par `ask` : ne restent ici que ceux du joueur.
            Func::EVP | Func::ResetAI | Func::AddScriptPackage | Func::RemoveScriptPackage => {
                if on != self.player_form {
                    self.effects.push(Effect::Reconsider(on));
                } else if func == Func::AddScriptPackage {
                    self.effects.push(Effect::PlayerPackage(form(0)));
                } else if func == Func::RemoveScriptPackage {
                    self.effects.push(Effect::PlayerPackage(0));
                }
            }
            Func::PlayIdle => self.effects.push(Effect::Gesture { who: on, idle: form(0) }),
            Func::Look => self.effects.push(Effect::Gaze { who: on, at: form(0) }),
            Func::StopLook => self.effects.push(Effect::Gaze { who: on, at: 0 }),
            Func::IsCurrentFurnitureRef => return Value::of(form(0) != 0 && self.furniture_of(on) == form(0)),
            Func::IsTalking => return Value::of(self.talk.talking != 0 && self.talk.talking == on),
            Func::IsPlayerTagSkill => {
                return Value::of(actor_value_code(&word(0)).is_some_and(|code| self.player.tags.contains(&code)));
            }
            Func::GetIsSex => return Value::of(self.female(on) == (word(0) == "female")),
            // `player.HasPerk X` rend le rang : 0 si le joueur ne l'a pas. Les autres
            // personnages n'ont pas encore d'aptitudes.
            Func::HasPerk => {
                let rank = match on == self.player_form {
                    true => self.player.perks.get(&form(0)).copied().unwrap_or(0),
                    false => 0,
                };
                return Value::Number(f32::from(rank));
            }
            Func::SexChange => {
                if on == self.player_form {
                    self.player.female = word(0) == "female";
                }
            }
            Func::GetPlayerName => self.effects.push(Effect::Open(Menu::Name)),
            Func::ShowRaceMenu => self.effects.push(Effect::Open(Menu::Race)),
            Func::ShowLoveTesterMenu => self.effects.push(Effect::Open(Menu::Special)),
            Func::SetTagSkills => self.effects.push(Effect::Open(Menu::TagSkills)),
            Func::ShowTraitMenu => self.effects.push(Effect::Open(Menu::Traits)),
            Func::SetHardcore => self.set_hardcore(values.first().is_some_and(|v| v.number() != 0.0)),
            Func::IsHardcore => return Value::of(self.player.hardcore),
            _ => {}
        }
        Value::ZERO
    }
}
