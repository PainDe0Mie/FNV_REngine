//! Le langage de script du jeu : l'analyser, et plus tard l'exécuter.
//!
//! Fallout New Vegas livre ses 2 576 scripts **en clair**, à côté du bytecode compilé. Chaque
//! record `SCPT` porte un `SCTX` qui contient le source tel que l'auteur l'a écrit, commentaires
//! compris. C'est ce qui rend ce module possible : il n'y a pas de machine à pile propriétaire à
//! rétro-concevoir, seulement un petit langage à lire.
//!
//! Petit, vraiment : 100 812 lignes de code sur les 10 684 sources du fichier n'appellent que
//! **385 fonctions** distinctes, dont 17 suffisent à couvrir la moitié des appels et 53 les trois
//! quarts. La grammaire tient en une page — et sa seule vraie difficulté est que les arguments ne
//! sont ni parenthésés ni séparés : `SetObjectiveDisplayed VMS38 10 1` juxtapose les siens.
//!
//! Ce qui rend malgré tout l'analyse décidable sans connaître la moindre fonction, c'est que les
//! arguments sont toujours des **atomes** — un nombre, une chaîne, un nom, éventuellement pointé.
//! Une expression n'apparaît en position d'argument qu'entre parenthèses. On peut donc avaler les
//! arguments tant que le jeton suivant peut en commencer un, et s'arrêter au premier opérateur :
//! dans `if GetStage VMS38 >= 10`, c'est le `>=` qui ferme la liste, pas une connaissance
//! préalable de l'arité de `GetStage`. Et c'est heureux, car cette arité n'est pas fixe :
//! `ShowMessage` prend un à trois arguments selon les appels, `SetEnemy` deux à quatre.

//! Le chemin est en trois temps, et chacun jette ce dont le suivant n'a pas besoin :
//!
//! 1. [`parse`] va du texte à un arbre, sans rien savoir du jeu — un nom y reste un nom.
//! 2. [`link`] résout ces noms contre le plugin, une fois pour toutes : une variable devient un
//!    rang, une fonction un numéro, un objet un FormID. C'est là que se gagne le temps.
//! 3. [`exec`] fait tourner le résultat, sans jamais reconsulter la moindre table de noms.

mod exec;
mod func;
mod link;
pub use link::numbered;
mod parse;

// Seulement ce que le jeu consomme aujourd'hui : les états de quête et du joueur sont là parce que
// le Pip-Boy les affiche.
pub use exec::{Activation, Change, Crime, Cry, Effect, Frame, Geiger, ailment, Limp, Machine, MachineSave, Menu, Modifiers, PlayerState, Pocket, QuestState, Situation, Swing, Taken, Wounds, actor_value_code, alignment, point, standing_in, standing_title, xp_for};
pub use exec::feats::stat;
pub use exec::gambling;
pub use exec::felt;
pub use exec::{mended, protection, vigour, worth};
pub(crate) use exec::Analysis;
#[cfg(test)]
pub(crate) use parse::Event;
