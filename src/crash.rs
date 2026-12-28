//! Dire pourquoi le jeu s'arrête. Lancé d'un double-clic, il ferme sa console avec lui, et l'erreur
//! disparaissait avant d'être lue.

use std::panic::{self, PanicHookInfo};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Dernier relevé de la carte graphique, en Mio : employés, dont textures, et sa taille. Il dit ce qui
/// l'a remplie quand elle déborde.
pub static CARD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Une erreur du fil principal s'écrit dans `REngine/Plantage.txt` et s'affiche dans une fenêtre.
/// `quiet` : une capture ou une mesure n'a personne à prévenir.
pub fn watch(quiet: bool) {
    if quiet {
        return;
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        usual(info);
        // Un fil secondaire peut échouer sans arrêter la partie.
        if std::thread::current().name() != Some("main") || SAID.swap(true, Ordering::Relaxed) {
            return;
        }
        let said = explain(info);
        let kept = crate::preferences::directory().map(|dir| dir.join("Plantage.txt")).filter(|path| {
            path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(path, &said).is_ok()
        });
        let place = kept.map_or_else(String::new, |path| format!("\n\nCe message est gardé dans {}", path.display()));
        tell(&format!("{said}{place}"));
    }));
}

fn explain(info: &PanicHookInfo) -> String {
    let payload = info.payload();
    let what = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    let place = info.location().map(|at| format!("\n({at})")).unwrap_or_default();
    let [used, textures, card] = [0, 1, 2].map(|i| CARD[i].load(Ordering::Relaxed));
    format!("{}{place}\n\nMémoire vidéo : {used} Mio employés sur {card}, dont {textures} de textures.", describe(what.unwrap_or("erreur inconnue")))
}

fn describe(what: &str) -> String {
    match what.contains("Out of Memory") {
        true => format!("La carte graphique n'a plus de mémoire libre. Choisissez des textures plus petites dans les options.\n\n{what}"),
        false => format!("REngine s'est arrêté sur une erreur.\n\n{what}"),
    }
}

#[cfg(windows)]
fn tell(text: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: *mut std::ffi::c_void, text: *const u16, title: *const u16, kind: u32) -> i32;
    }
    const ERROR_ON_TOP: u32 = 0x10 | 0x4_0000;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("FNV REngine"));
    // SAFETY : deux chaînes terminées par un zéro, vivantes pendant l'appel ; aucune fenêtre parente.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), ERROR_ON_TOP) };
}

#[cfg(not(windows))]
fn tell(_: &str) {}

#[cfg(test)]
mod tests {
    #[test]
    fn a_full_card_gets_advice_and_anything_else_its_own_words() {
        assert!(super::describe("wgpu error: Out of Memory").contains("textures plus petites"));
        assert!(super::describe("indice 3").ends_with("indice 3"));
    }
}
