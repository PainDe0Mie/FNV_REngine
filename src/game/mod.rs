//! Ce que le moteur simule plutôt que ce qu'il dessine : le sol tel qu'on le touche, le
//! personnage qui marche dessus, sa fiche, et les écrans qui s'interposent entre lui et le joueur.
//!
//! La frontière avec `render` est celle-ci : `render` ne connaît qu'une caméra — une position et
//! deux angles — et des triangles. `game` décide *où* cette position a le droit d'être, et *quoi*
//! afficher. Aucun de ces modules n'ouvre de fenêtre ni ne parle au GPU : ils se testent tous sans.

pub mod activate;
pub mod animation;
pub mod animator;
pub mod barter;
pub mod rest;
pub mod wheel;
pub mod gesture;
pub mod handling;
pub mod character;
pub mod casino;
pub mod chargen;
pub mod collision;
pub mod rays;
pub mod console;
pub mod container;
pub mod craft;
pub mod controls;
pub mod dialogue;
pub mod display;
pub mod hacking;
pub mod hud;
pub mod levelup;
pub mod lockpick;
pub mod mend;
pub mod menu;
pub mod movie;
pub mod navigation;
pub mod people;
pub mod physics;
pub mod outline;
pub mod pipboy;
pub mod player;
pub mod poise;
pub mod radio;
pub mod ragdoll;
pub mod reflectron;
pub mod script;
pub mod sky;
pub mod talk;
pub mod terminal;
pub mod vats;
pub mod vigor;
pub mod terrain;
pub mod tile;
pub mod wake;
#[cfg(test)]
mod story;
