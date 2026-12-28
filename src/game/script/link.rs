//! De l'arbre au code exécutable : résoudre chaque nom une bonne fois pour toutes.
//!
//! L'analyseur ne peut pas savoir ce que désigne un nom. Rien, dans la syntaxe, ne distingue
//! `iCount` d'une variable, `GetStage` d'une fonction et `VMS38` d'un objet du plugin : les trois
//! s'écrivent pareil. Une machine naïve trancherait donc à l'exécution, en interrogeant trois
//! tables de hachage — et le referait à chaque image, pour chaque nom, éternellement.
//!
//! Ce module tranche **une fois, au chargement**. Il produit un arbre où chaque feuille est déjà
//! un entier : le rang d'une variable dans sa table, le numéro d'une fonction, un FormID. Ce que
//! l'exécution appelait « chercher `iCount` » devient « lire la case 3 ». Le gain n'est pas
//! théorique : les 1 160 références à bloc `GameMode` de la Mojave totalisent 87 089 lignes de
//! source, et chaque ligne porte plusieurs noms.
//!
//! **Ce module ne réécrit jamais ce que le jeu dit.** Un script qui teste trois fois la même
//! chose la testera trois fois. C'est délibéré : ces redondances ne sont pas des maladresses à
//! corriger mais des conditions qui, dans le vrai jeu, ne sont pas toujours vraies en même temps —
//! et un moteur qui « améliore » la logique du jeu ne joue plus au même jeu. On accélère le
//! chemin, pas la destination.

use std::collections::HashMap;

use crate::formats::esm::EsmContents;

use super::func::{Func, Support, Vocabulary};
use super::parse::{self, BinOp, Event, UnaryOp, VarKind, Variable};

/// Le FormID du joueur, que le langage désigne par le mot `player`.
///
/// C'est un mot du compilateur, pas un record : le plugin nomme `PlayerREF` la référence qui le
/// porte, et les scripts écrivent indifféremment l'un ou l'autre.
pub const PLAYER: u32 = 0x14;

/// Ce que désigne le préfixe d'un appel pointé : le `rSelf` de `rSelf.Disable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Un objet nommé du plugin, résolu en FormID.
    Form(u32),
    /// Une variable locale de type `ref`, qui contiendra la référence à l'exécution.
    Local(u16),
    /// Un préfixe que rien n'explique. L'appel se fera sur personne et rendra 0.
    Nobody,
}

/// Une expression dont tous les noms sont résolus.
#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    Number(f32),
    Text(String),
    /// Une variable du script courant, par son rang.
    Local(u16),
    /// Une variable d'un autre script, désigné par son porteur.
    Remote { owner: Owner, slot: u16 },
    /// Une variable globale du plugin, par son rang dans la table de la machine.
    Global(u16),
    /// Un objet du plugin cité par son nom.
    Form(u32),
    /// Un appel au moteur.
    Call { func: Func, on: Option<Owner>, args: Vec<Code> },
    /// Un mot que rien n'explique.
    ///
    /// Le plus souvent un mot-clé d'argument — le `Forward` de `PlayGroup Forward 1`, le
    /// `Interface` de `ShowMessage … Interface`. Il vaut 0 et se garde sous son nom, parce qu'une
    /// fonction pourra vouloir le lire tel quel.
    Word(String),
    Unary { op: UnaryOp, value: Box<Code> },
    Binary { op: BinOp, left: Box<Code>, right: Box<Code> },
}

/// Où écrire le résultat d'un `set`.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Local(u16),
    Remote { owner: Owner, slot: u16 },
    Global(u16),
    /// Une destination que rien n'explique. L'affectation est perdue — et signalée, car une
    /// écriture qui disparaît en silence fausse tout ce qui la relit.
    Nowhere(String),
}

/// Une instruction exécutable.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Set { slot: Slot, value: Code },
    Do(Code),
    If { branches: Vec<(Code, Vec<Step>)>, otherwise: Vec<Step> },
    Return,
}

/// Un bloc d'événement, prêt à tourner.
#[derive(Debug, Clone, PartialEq)]
pub struct Handler {
    pub event: Event,
    pub filter: Vec<String>,
    pub body: Vec<Step>,
}

/// Un script lié : plus aucun nom, rien que des rangs.
#[derive(Debug, Clone, PartialEq)]
pub struct Routine {
    pub name: String,
    pub variables: Vec<Variable>,
    pub blocks: Vec<Handler>,
}

impl Routine {
    /// Le bloc qui répond à cet événement, s'il existe.
    pub fn handler(&self, event: &Event) -> Option<&Handler> {
        self.blocks.iter().find(|b| &b.event == event)
    }

    /// Tous les blocs qui répondent à cet événement, dans l'ordre du script.
    ///
    /// Un script peut en écrire deux du même genre, et le jeu les joue l'un après l'autre : le légat
    /// Lanius ne félicite le joueur que dans son second `OnActivate`.
    pub fn handlers<'a>(&'a self, event: &'a Event) -> impl Iterator<Item = &'a Handler> {
        self.blocks.iter().filter(move |b| &b.event == event)
    }
}

/// Ce que le liage a rencontré, pour pouvoir le dire.
#[derive(Debug, Default, Clone)]
pub struct Report {
    /// Appels tombant sur une fonction que le moteur tient.
    pub kept: u32,
    /// Appels tombant sur une fonction reconnue mais pas encore tenue.
    pub pending: u32,
    /// Appels sur un nom que le moteur ne connaît pas du tout, comptés par nom.
    pub unknown: HashMap<String, u32>,
    /// Fonctions reconnues mais non tenues, comptées par fonction.
    pub pending_by_func: HashMap<Func, u32>,
    /// Affectations dont la destination n'a pas pu être résolue.
    pub lost_writes: Vec<String>,
}

impl Report {
    /// Part des appels du jeu qui tombent sur une fonction réellement tenue.
    ///
    /// Mesurée, pas estimée : c'est le seul chiffre qui dise où l'on en est.
    pub fn coverage(&self) -> f32 {
        let total = self.kept + self.pending + self.unknown.values().sum::<u32>();
        match total {
            0 => 0.0,
            n => self.kept as f32 / n as f32,
        }
    }
}

/// Résout les noms des scripts contre le contenu du plugin.
pub struct Linker<'a> {
    esm: &'a EsmContents,
    vocabulary: Vocabulary,
    /// Nom de chaque globale, par rang. La machine reçoit la table à la fin.
    global_names: Vec<String>,
    global_index: HashMap<String, u16>,
    player: u32,
    /// Le record qui porte le code qu'on lie : un nom que deux DLC emploient désigne celui du sien.
    pub asker: u32,
    pub report: Report,
}

impl<'a> Linker<'a> {
    pub fn new(esm: &'a EsmContents) -> Self {
        Self {
            esm,
            vocabulary: Vocabulary::default(),
            global_names: Vec::new(),
            global_index: HashMap::new(),
            player: esm.forms_by_name.get("playerref").copied().unwrap_or(PLAYER),
            asker: 0,
            report: Report::default(),
        }
    }

    /// Reprend les rangs déjà donnés aux globales, pour lier du code à une machine qui tourne.
    pub fn resume(mut self, names: &[String]) -> Self {
        self.global_names = names.to_vec();
        self.global_index = names.iter().enumerate().map(|(rank, name)| (name.clone(), rank as u16)).collect();
        self
    }

    /// Les globales rencontrées, avec leur valeur de départ, dans l'ordre des rangs.
    pub fn globals(&self) -> Vec<(String, f32)> {
        self.global_names
            .iter()
            .map(|name| (name.clone(), self.esm.globals.get(name).copied().unwrap_or(0.0)))
            .collect()
    }

    /// Lie un script entier.
    pub fn link(&mut self, program: &parse::Program) -> Routine {
        let scope = Scope { variables: &program.variables };
        let blocks = program
            .blocks
            .iter()
            .map(|block| Handler {
                event: block.event.clone(),
                filter: block.filter.clone(),
                body: self.steps(&block.body, &scope),
            })
            .collect();
        Routine {
            name: program.name.clone(),
            variables: program.variables.clone(),
            blocks,
        }
    }

    /// Lie un fragment : le code d'une étape de quête ou d'une réplique.
    ///
    /// Un fragment n'a pas de variables à lui — il s'exécute dans le contexte de la quête qui le
    /// porte, dont il peut lire et écrire les variables.
    pub fn link_fragment(&mut self, body: &[parse::Stmt], variables: &[Variable]) -> Vec<Step> {
        self.steps(body, &Scope { variables })
    }

    fn steps(&mut self, body: &[parse::Stmt], scope: &Scope) -> Vec<Step> {
        body.iter().map(|stmt| self.step(stmt, scope)).collect()
    }

    fn step(&mut self, stmt: &parse::Stmt, scope: &Scope) -> Step {
        match stmt {
            parse::Stmt::Set { target, name, value } => Step::Set {
                slot: self.slot(target.as_deref(), name, scope),
                value: self.code(value, scope, Position::Argument),
            },
            // Un appel seul sur sa ligne : c'est là, et là seulement, qu'un nom inconnu est une
            // fonction manquante plutôt qu'un mot-clé d'argument.
            parse::Stmt::Call(expr) => Step::Do(self.code(expr, scope, Position::Statement)),
            parse::Stmt::If { branches, otherwise } => Step::If {
                branches: branches
                    .iter()
                    .map(|(cond, body)| {
                        (self.code(cond, scope, Position::Argument), self.steps(body, scope))
                    })
                    .collect(),
                otherwise: self.steps(otherwise, scope),
            },
            parse::Stmt::Return => Step::Return,
        }
    }

    fn slot(&mut self, target: Option<&str>, name: &str, scope: &Scope) -> Slot {
        if let Some(target) = target {
            let owner = self.owner(target, scope);
            if let Some(slot) = self.remote_slot(owner, name) {
                return Slot::Remote { owner, slot };
            }
            let lost = format!("{target}.{name}");
            self.report.lost_writes.push(lost.clone());
            return Slot::Nowhere(lost);
        }
        if let Some(slot) = scope.slot(name) {
            return Slot::Local(slot);
        }
        if let Some(global) = self.global(name) {
            return Slot::Global(global);
        }
        self.report.lost_writes.push(name.to_string());
        Slot::Nowhere(name.to_string())
    }

    fn code(&mut self, expr: &parse::Expr, scope: &Scope, position: Position) -> Code {
        match expr {
            parse::Expr::Number(n) => Code::Number(*n),
            parse::Expr::Text(t) => Code::Text(t.clone()),
            parse::Expr::Unary { op, value } => Code::Unary {
                op: *op,
                value: Box::new(self.code(value, scope, Position::Argument)),
            },
            parse::Expr::Binary { op, left, right } => Code::Binary {
                op: *op,
                left: Box::new(self.code(left, scope, Position::Argument)),
                right: Box::new(self.code(right, scope, Position::Argument)),
            },
            parse::Expr::Name { target, name, args } => self.name(target.as_deref(), name, args, scope, position),
        }
    }

    fn name(
        &mut self,
        target: Option<&str>,
        name: &str,
        args: &[parse::Expr],
        scope: &Scope,
        position: Position,
    ) -> Code {
        // Les arguments se lisent toujours comme des arguments, quel que soit le contexte de
        // l'appel qui les porte.
        // Les visages d'un Securitron sont des mots, dont deux nomment aussi quelqu'un : Victor et M. House.
        let called = self.vocabulary.look_up(name).map(|(func, _)| func);
        let faces = called == Some(Func::SetSecuritronExpression);
        // Un axe aussi est un mot : Lonesome Road et Old World Blues ont chacun un objet nommé « z », et
        // plus aucun script du jeu ne tournait ni n'élevait rien dès qu'une des deux était là.
        let turns = matches!(called, Some(Func::SetPos | Func::SetAngle | Func::Rotate | Func::GetPos));
        let axis = |name: &str| matches!(name, "x" | "y" | "z" | "X" | "Y" | "Z");
        let args: Vec<Code> = args
            .iter()
            .enumerate()
            .map(|(i, a)| match a {
                parse::Expr::Name { target: None, name, .. } if faces && i > 0 || turns && i == 0 && axis(name) => Code::Word(name.clone()),
                _ => self.code(a, scope, Position::Argument),
            })
            .collect();

        if let Some(target) = target {
            let owner = self.owner(target, scope);
            // Une variable d'un autre script se lit avant une fonction : `VMS38.bDone` désigne la
            // variable, même s'il existait une fonction du même nom.
            if args.is_empty() {
                if let Some(slot) = self.remote_slot(owner, name) {
                    return Code::Remote { owner, slot };
                }
            }
            return match self.vocabulary.look_up(name) {
                Some((func, support)) => {
                    self.note(func, support);
                    Code::Call { func, on: Some(owner), args }
                }
                None => {
                    self.note_unknown(name, position);
                    Code::Word(name.to_string())
                }
            };
        }

        // Sans préfixe, l'ordre est celui du compilateur du jeu : une variable locale l'emporte
        // sur tout le reste, puis vient le moteur, puis le plugin.
        if args.is_empty() {
            if let Some(slot) = scope.slot(name) {
                return Code::Local(slot);
            }
        }
        if let Some((func, support)) = self.vocabulary.look_up(name) {
            self.note(func, support);
            return Code::Call { func, on: None, args };
        }
        if args.is_empty() {
            if let Some(global) = self.global(name) {
                return Code::Global(global);
            }
            // `player` avant le plugin : c'est aussi l'identifiant de l'objet de base du joueur
            // (0x7), et le lier à celui-ci faisait échouer chaque `IsActionRef player` du jeu — le
            // testeur de VIGUEUR de Doc ne voyait jamais arriver le joueur.
            if name.eq_ignore_ascii_case("player") {
                return Code::Form(self.player);
            }
            if let Some(form) = self.form_called(name) {
                return Code::Form(form);
            }
        }
        self.note_unknown(name, position);
        Code::Word(name.to_string())
    }

    fn note(&mut self, func: Func, support: Support) {
        match support {
            Support::Kept => self.report.kept += 1,
            Support::Pending(_) => {
                self.report.pending += 1;
                *self.report.pending_by_func.entry(func).or_default() += 1;
            }
        }
    }

    /// Un nom inconnu ne se compte que s'il était en position d'appel.
    ///
    /// Ailleurs, c'est presque toujours un mot-clé : `Forward`, `Left`, `Interface`. Les compter
    /// comme des fonctions manquantes noierait la vraie liste — c'est exactement l'erreur que
    /// faisait le décompte brut, qui rangeait `Forward` au vingtième rang des fonctions du jeu.
    fn note_unknown(&mut self, name: &str, position: Position) {
        if position == Position::Statement {
            *self.report.unknown.entry(name.to_ascii_lowercase()).or_default() += 1;
        }
    }

    fn form_called(&self, name: &str) -> Option<u32> {
        self.esm.named(name, self.asker).or_else(|| numbered(name))
    }

    fn owner(&mut self, target: &str, scope: &Scope) -> Owner {
        if let Some(slot) = scope.slot(target) {
            return Owner::Local(slot);
        }
        if target.eq_ignore_ascii_case("player") {
            return Owner::Form(self.player);
        }
        match self.form_called(target) {
            Some(form) => Owner::Form(form),
            None => Owner::Nobody,
        }
    }

    /// Le rang d'une variable dans le script attaché à `owner`.
    ///
    /// La table de variables vient du bytecode compilé par le jeu, pas de notre analyse : c'est
    /// elle qui fait foi pour l'ordre des rangs, et elle a déjà été vérifiée contre l'analyseur
    /// sur les 2 576 scripts du plugin.
    fn remote_slot(&self, owner: Owner, name: &str) -> Option<u16> {
        let Owner::Form(form) = owner else { return None };
        let variables = &self.esm.scripts.get(&self.script_of(form)?)?.variables;
        variables
            .iter()
            .position(|v| v.eq_ignore_ascii_case(name))
            .map(|i| i as u16)
    }

    /// Le script d'un objet nommé, qu'il soit un objet de base ou une référence posée.
    ///
    /// **Une référence ne porte jamais son script elle-même** : mesuré sur les 314 133 placements
    /// du plugin, pas un seul n'a de `SCRI` en propre. Il vient toujours de l'objet de base. Or
    /// les scripts désignent leurs porteurs de variables par le nom de la *référence* —
    /// `NellisArgyllREF.FindPlayer`, `VMS21aJoanaFirstMeetCodeBox.bFirstTime` — si bien
    /// qu'interroger la seule table des objets de base laisse tomber 976 affectations du jeu.
    fn script_of(&self, form: u32) -> Option<u32> {
        if let Some(&script) = self.esm.object_scripts.get(&form) {
            return Some(script);
        }
        let base = self.esm.bases.get(&form)?;
        self.esm.object_scripts.get(base).copied()
    }

    fn global(&mut self, name: &str) -> Option<u16> {
        let key = name.to_ascii_lowercase();
        if let Some(&index) = self.global_index.get(&key) {
            return Some(index);
        }
        if !self.esm.globals.contains_key(&key) {
            return None;
        }
        let index = self.global_names.len() as u16;
        self.global_names.push(key.clone());
        self.global_index.insert(key, index);
        Some(index)
    }
}

/// Là où un nom apparaît, ce qui décide de ce qu'on conclut de son ignorance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    /// Seul en tête d'instruction : un inconnu est une fonction manquante.
    Statement,
    /// Partout ailleurs : un inconnu est presque toujours un mot-clé.
    Argument,
}

/// Les variables visibles depuis le script en cours de liage.
struct Scope<'a> {
    variables: &'a [Variable],
}

impl Scope<'_> {
    fn slot(&self, name: &str) -> Option<u16> {
        self.variables
            .iter()
            .position(|v| v.name.eq_ignore_ascii_case(name))
            .map(|i| i as u16)
    }
}

/// `ref00162BD6` : la plupart des gens et des objets posés dans le monde n'ont pas de nom d'éditeur, et
/// la console ne pouvait pas leur parler.
pub fn numbered(name: &str) -> Option<u32> {
    let (head, digits) = name.split_at_checked(3)?;
    (head.eq_ignore_ascii_case("ref") && digits.len() == 8).then(|| u32::from_str_radix(digits, 16).ok())?
}

/// Le type déclaré d'une variable, pour la machine.
pub fn kind_of(variables: &[Variable], slot: u16) -> VarKind {
    variables.get(slot as usize).map_or(VarKind::Integer, |v| v.kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::Script as EsmScript;
    use crate::game::script::parse::parse_script;

    fn esm() -> EsmContents {
        let mut esm = EsmContents::default();
        esm.forms_by_name.insert("vms38".into(), 0x1000);
        esm.forms_by_name.insert("goodspringsdoor".into(), 0x2000);
        esm.forms_by_name.insert("playerref".into(), 0x14);
        esm.globals.insert("timescale".into(), 30.0);
        // La quête VMS38 porte un script à deux variables : c'est sa table qui donne les rangs.
        esm.object_scripts.insert(0x1000, 0x9000);
        esm.scripts.insert(
            0x9000,
            EsmScript {
                editor_id: "VMS38Script".into(),
                kind: crate::formats::esm::ScriptKind::Quest,
                source: String::new(),
                variables: vec!["bStarted".into(), "iCount".into()],
                indices: Vec::new(),
            },
        );
        esm
    }

    #[test]
    fn a_nameless_reference_answers_to_its_number() {
        let esm = esm();
        let linker = Linker::new(&esm);
        let known = ["ref00162BD6", "REF0000002a", "GoodspringsDoor", "ref162BD6", "ref00162BDZ", "réf00162BD"].map(|name| linker.form_called(name));
        assert_eq!(known, [Some(0x162BD6), Some(0x2A), Some(0x2000), None, None, None]);
    }

    fn link(source: &str) -> (Routine, Report) {
        let esm = esm();
        let program = parse_script(source).expect("analyse");
        let mut linker = Linker::new(&esm);
        let routine = linker.link(&program);
        (routine, linker.report.clone())
    }

    fn first(routine: &Routine) -> &Step {
        &routine.blocks[0].body[0]
    }

    /// Le cœur de l'affaire : une variable locale devient un rang, pas une chaîne.
    #[test]
    fn a_local_variable_becomes_a_rank() {
        let (routine, _) = link("scn S\nshort iTick\nshort iOther\nbegin GameMode\nset iOther to iTick\nend\n");
        assert_eq!(
            *first(&routine),
            Step::Set { slot: Slot::Local(1), value: Code::Local(0) },
            "les deux noms doivent avoir disparu au profit de leurs rangs"
        );
    }

    #[test]
    fn a_function_becomes_a_number_and_its_arguments_stay_in_order() {
        let (routine, report) = link("scn S\nbegin GameMode\nSetStage VMS38 10\nend\n");
        assert_eq!(
            *first(&routine),
            Step::Do(Code::Call {
                func: Func::SetStage,
                on: None,
                args: vec![Code::Form(0x1000), Code::Number(10.0)],
            })
        );
        assert_eq!(report.kept, 1);
    }

    #[test]
    fn a_dotted_call_remembers_who_it_is_called_on() {
        let (routine, _) = link("scn S\nbegin GameMode\nplayer.AddItem Caps001 5\nend\n");
        let Step::Do(Code::Call { func, on, .. }) = first(&routine) else {
            panic!("un appel pointé");
        };
        assert_eq!(*func, Func::AddItem);
        assert_eq!(*on, Some(Owner::Form(0x14)), "`player` désigne PlayerREF");
    }

    /// Le piège qui coûtait 976 affectations du plugin : les scripts nomment la **référence**
    /// posée — `NellisArgyllREF.FindPlayer` — alors que le script est porté par son objet de
    /// base. Aucune des 314 133 références du jeu n'en porte un en propre.
    #[test]
    fn a_variable_reached_through_a_placed_reference_finds_its_script() {
        let mut esm = esm();
        esm.forms_by_name.insert("boiteacode".into(), 0x3000);
        // La référence 0x3000 pointe sur l'objet de base 0x1000, qui porte le script.
        esm.bases.insert(0x3000, 0x1000);

        let program = parse_script("scn S\nbegin GameMode\nset BoiteACode.iCount to 4\nend\n").unwrap();
        let mut linker = Linker::new(&esm);
        let routine = linker.link(&program);
        assert_eq!(
            *first(&routine),
            Step::Set {
                slot: Slot::Remote { owner: Owner::Form(0x3000), slot: 1 },
                value: Code::Number(4.0),
            }
        );
        assert!(linker.report.lost_writes.is_empty(), "aucune écriture ne doit se perdre");
    }

    /// `VMS38.bStarted` lit la variable de la quête, dont le rang vient de sa table compilée.
    #[test]
    fn a_foreign_variable_resolves_through_its_owner_script() {
        let (routine, _) = link("scn S\nshort x\nbegin GameMode\nset x to VMS38.iCount\nend\n");
        assert_eq!(
            *first(&routine),
            Step::Set {
                slot: Slot::Local(0),
                value: Code::Remote { owner: Owner::Form(0x1000), slot: 1 },
            }
        );
    }

    #[test]
    fn a_global_of_the_plugin_gets_a_rank_of_its_own() {
        let esm = esm();
        let program = parse_script("scn S\nshort x\nbegin GameMode\nset x to TimeScale\nend\n").unwrap();
        let mut linker = Linker::new(&esm);
        let routine = linker.link(&program);
        assert_eq!(
            *first(&routine),
            Step::Set { slot: Slot::Local(0), value: Code::Global(0) }
        );
        assert_eq!(linker.globals(), vec![("timescale".to_string(), 30.0)]);
    }

    /// Le piège mesuré : `Forward` n'est pas une fonction manquante, c'est un mot-clé. Le compter
    /// comme telle noierait la vraie liste des manques.
    #[test]
    fn a_keyword_argument_is_not_a_missing_function() {
        let (_, report) = link("scn S\nbegin GameMode\nPlayGroup Forward 1\nAddAchievement 1\nend\n");
        assert!(
            report.unknown.is_empty(),
            "`Forward` est un argument, pas un appel : {:?}",
            report.unknown
        );
        assert_eq!(report.pending, 1, "AddAchievement, elle, est bien reconnue sans être tenue");
    }

    /// Mais un vrai inconnu en tête d'instruction doit se compter, sinon on ne saura jamais ce
    /// qui manque.
    #[test]
    fn an_unknown_call_is_counted_by_name() {
        let (_, report) = link("scn S\nbegin GameMode\nUnDeNosJoursOnVerra 1\nend\n");
        assert_eq!(report.unknown.get("undenosjoursonverra"), Some(&1));
    }

    /// Une écriture qui ne mène nulle part ne doit pas disparaître en silence.
    #[test]
    fn a_write_with_no_destination_is_reported() {
        let (routine, report) = link("scn S\nbegin GameMode\nset iInconnue to 3\nend\n");
        assert_eq!(
            *first(&routine),
            Step::Set { slot: Slot::Nowhere("iInconnue".into()), value: Code::Number(3.0) }
        );
        assert_eq!(report.lost_writes, ["iInconnue"]);
    }

    #[test]
    fn coverage_counts_calls_not_functions() {
        let (_, report) = link(
            "scn S\nbegin GameMode\nSetStage VMS38 10\nSetStage VMS38 20\nAddAchievement 1\nend\n",
        );
        assert_eq!(report.kept, 2);
        assert_eq!(report.pending, 1);
        assert!((report.coverage() - 2.0 / 3.0).abs() < 1e-6);
    }
}
