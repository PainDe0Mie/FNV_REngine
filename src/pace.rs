//! Demande à Windows de ne pas brider le moteur quand sa fenêtre n'est pas au premier plan.
//!
//! Windows 11 range d'office dans son « mode efficacité » un programme dont on ne voit pas la fenêtre :
//! ses fils n'ont plus droit qu'à quelques cœurs lents. Mesuré sur vingt cœurs pendant le chargement de
//! la carte entière : six fils prêts, un seul qui tourne, et jusqu'à deux minutes au lieu de trente-cinq
//! secondes. Passer à une autre fenêtre pendant un chargement suffisait à l'allonger d'autant.

#[cfg(windows)]
pub(crate) fn keep_full_speed() {
    /// `PROCESS_POWER_THROTTLING_STATE` : ce qu'on décide soi-même, puis ce qu'on accepte.
    #[repr(C)]
    struct Throttling {
        version: u32,
        control: u32,
        state: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetProcessInformation(process: *mut std::ffi::c_void, class: i32, info: *const Throttling, size: u32) -> i32;
    }
    const POWER_THROTTLING: i32 = 4;
    /// La vitesse d'exécution, puis la finesse des minuteurs, bridée elle aussi hors de vue.
    const SPEED_AND_TIMERS: u32 = 0x1 | 0x4;
    let ours = |control| Throttling { version: 1, control, state: 0 };
    let size = size_of::<Throttling>() as u32;
    // SAFETY : la structure vit pendant l'appel et sa taille est la sienne ; le pseudo-descripteur du
    // processus courant est toujours valable.
    let ask = |control| unsafe { SetProcessInformation(GetCurrentProcess(), POWER_THROTTLING, &ours(control), size) != 0 };
    // Windows 10 ne connaît pas les minuteurs et refuse alors la demande entière.
    if !ask(SPEED_AND_TIMERS) && !ask(0x1) {
        eprintln!("[Main] Windows garde le droit de ralentir le moteur hors du premier plan.");
    }
}

#[cfg(not(windows))]
pub(crate) fn keep_full_speed() {}
