//! Le vocabulaire du moteur : quelles fonctions existent, et lesquelles font vraiment quelque chose.
//!
//! Les 385 fonctions du jeu ne se valent pas. Mesurées sur les 27 172 appels du plugin, dix-sept
//! d'entre elles en couvrent la moitié et cinquante-trois les trois quarts — et la tête de ce
//! classement n'est pas ce qu'on croirait. Ce ne sont ni les combats ni les déplacements : ce sont
//! `SetObjectiveDisplayed` (2 132 appels), `SetObjectiveCompleted` (1 813) et `SetStage` (1 653),
//! trois fonctions de **comptabilité de quête** qui ne simulent rien. Elles cochent des cases dans
//! un journal. C'est la raison pour laquelle les quêtes du jeu peuvent avancer bien avant que le
//! combat n'existe.
//!
//! Chaque fonction déclare ici si elle est **tenue** ou seulement **reconnue**. La distinction
//! n'est pas cosmétique : une fonction reconnue mais non tenue rend 0 et le signale une fois, ce
//! qui permet de mesurer la couverture réelle au lieu de l'estimer. Sans elle, un script qui
//! demande `GetParentRef` recevrait 0 et conclurait qu'il n'a pas de parent, sans que rien ne
//! distingue cette réponse d'une vraie.

use std::collections::HashMap;

/// Une fonction du moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Func {
    // --- Comptabilité de quête : la moitié du classement, et rien à simuler. ---
    SetStage,
    GetStage,
    GetStageDone,
    SetObjectiveDisplayed,
    SetObjectiveCompleted,
    GetObjectiveDisplayed,
    GetObjectiveCompleted,
    StartQuest,
    StopQuest,
    CompleteQuest,
    CompleteAllObjectives,
    GetQuestRunning,
    GetQuestCompleted,
    SetQuestDelay,

    // --- Le monde : ce qu'on allume, éteint, efface ou active. ---
    Activate,
    GetSelf,
    GetActionRef,
    IsActionRef,
    GetLinkedRef,
    GetParentRef,
    Enable,
    Disable,
    GetDisabled,
    MarkForDelete,
    GetIsID,
    GetInCell,
    GetInWorldspace,
    IsInList,
    AddFormToFormList,
    GetDistance,
    IsInInterior,
    GetPos,
    SetPos,
    MoveTo,

    // --- Le joueur : ce qu'il voit, gagne et perd. ---
    ShowMessage,
    GetButtonPressed,
    MessageBox,
    RewardXP,
    RewardKarma,
    AddReputation,
    SetReputation,
    GetReputation,
    AddItem,
    RemoveItem,
    GetItemCount,
    AddNote,
    RemoveNote,
    GetHasNote,
    ResetHealth,
    ShowMap,
    AddAchievement,
    ForceActiveQuest,
    AddTopic,
    SetQuestObject,
    SetPCCanUsePowerArmor,
    ClearDestruction,
    Drop,
    DisablePlayerControls,
    SetInCharGen,
    EnablePlayerControls,
    GetPlayerControlsDisabled,
    GetPlayerLevel,

    // --- Le temps et le hasard. ---
    GetSecondsPassed,
    GameDaysPassed,
    GetCurrentTime,
    GetDayOfWeek,
    GetRandomPercent,

    // --- Arithmétique et réglages. ---
    Abs,
    GetGameSetting,
    GetGlobalValue,
    SetGlobalValue,

    // --- Reconnues, pas tenues : ce qui attend un système qui n'existe pas encore. ---
    SetEnemy,
    SetAlly,
    StartCombat,
    StopCombat,
    GetDead,
    GetHealthPercentage,
    Kill,
    Resurrect,
    SendAssaultAlarm,
    SetRestrained,
    SetActorsAI,
    SetRumble,
    GetInFaction,
    SetAV,
    GetAV,
    GetBaseAV,
    ModAV,
    RestoreAV,
    PlayGroup,
    PlayIdle,
    PlaySound,
    PlaySound3D,
    PlayMusic,
    SwapTexture,
    SetSecuritronExpression,
    EnterTrigger,
    DamageObject,
    SetActorRefEssential,
    SetActorFullName,
    SetAngle,
    Rotate,
    ForceWeather,
    ReleaseWeather,
    AutoSave,
    IsPcSleeping,
    WakeUpPc,
    ShowSleepWaitMenu,
    SetPcSleepHours,
    ResetInventory,
    SetPlayerTagSkill,
    DispelAllSpells,
    Dispel,
    ExitGame,
    SetDestroyed,
    SetOpenState,
    ApplyImageSpaceModifier,
    RemoveImageSpaceModifier,
    IsImagespaceActive,
    RemoveMe,
    EVP,
    ShowBarterMenu,
    ShowRecipeMenu,
    ShowRepairMenu,
    IncrementScriptedChallenge,
    StartRadioConversation,
    DetonatePlacedExplosives,
    FireWeapon,
    UseWeapon,
    AddItemToLeveledList,
    RemoveRecurringFromChallenge,
    GetPcMiscStat,
    ModPcMiscStat,
    SetActorAlpha,
    PushActorAway,
    PipBoyRadio,
    PipBoyRadioOff,
    ResetQuest,
    ForceFlee,
    GetReputationThreshold,
    SetLevel,
    Say,
    SayTo,
    AddScriptPackage,
    RemoveScriptPackage,
    ResetAI,
    AddToFaction,
    RemoveFromFaction,
    PlaceAtMe,
    Look,
    StopLook,
    Unlock,
    Lock,
    GetLocked,
    GetLockLevel,
    GetOpenState,
    RemoveAllTypedItems,
    RemoveAllItems,
    EquipItem,
    UnequipItem,
    AddItemHealthPercent,
    DropMe,
    IgnoreCrime,
    KillActor,
    StopCombatAlarmOnActor,
    SetUnconscious,
    GetUnconscious,
    GetKnockedState,
    ForceAV,
    SetPlayerTeammate,
    StartConversation,
    AddPerk,
    RemovePerk,
    HasPerk,
    RemoveSpell,
    CastImmediateOnSelf,
    DamageActorValue,
    AddSpell,
    GetXPForNextLevel,
    AddTagSkills,
    AddSpecialPoints,
    SetSpecialPoints,
    ResetXP,
    ShowAllMapMarkers,
    EnableFastTravel,
    ShowWarning,

    // --- Le début du jeu : la maison de Doc Mitchell. ---
    IsCurrentFurnitureRef,
    IsTalking,
    IsPlayerTagSkill,
    GetIsSex,
    SexChange,
    GetPlayerName,
    ShowRaceMenu,
    ShowLoveTesterMenu,
    SetTagSkills,
    ShowTraitMenu,
    SetHardcore,
    IsHardcore,

    // --- Le crime, la propriété et les factions. ---
    AddReputationExact,
    RemoveReputation,
    SetFactionRank,
    RemoveFromAllFactions,
    SetPCEnemyOfFaction,
    ClearFactionPlayerEnemyFlag,
    GetPCEnemyOfFaction,
    SetOwnership,
    SetCellOwnership,
    ClearOwnership,
    SendTrespassAlarm,
    GetDetected,
    IsSneaking,

    // --- Les armes du joueur. ---
    IsWeaponOut,
    GetWeaponAnimType,
    GetEquipped,
    GetWeaponHealthPerc,
    SetWeaponHealthPerc,
    ModWeaponHealthPerc,

    // --- Ce qu'on demande du monde, et ce qu'on décide des gens : voir `exec::ask`. ---
    GetIsReference,
    IsInCombat,
    GetCombatTarget,
    GetInSameCell,
    IsPlayerInRegion,
    GetIsCurrentPackage,
    GetCurrentAIPackage,
    HasMagicEffect,
    IsSpellTarget,
    GetDestroyed,
    GetDestructionStage,
    IsKiller,
    GetSitting,
    GetSleeping,
    GetDeadCount,
    GetIsAlerted,
    SetAlert,
    GetPlayerTeammate,
    GetTalkedToPC,
    GetFactionRelation,
    GetActorFactionPlayerEnemy,
    GetPCIsSex,
    IsWeaponInList,
    HasLoaded3D,
    GetLOS,
    GetRestrained,
    SetGhost,
    SetEssential,
    GetContainer,
    GetContainerInventoryCount,
    GetIsCreatureType,
    IsWin32,
    IsDLCInstalled,
    IsConsole,
    PurgeCellBuffers,
    IsAnimPlaying,
    GetChallengeCompleted,
    GetCasinoWinningsLevel,
    ShowBlackjackMenu,
    ShowSlotMachineMenu,
    ShowRouletteMenu,
    MenuMode,
    SetIgnoreFriendlyHits,
    SetCombatStyle,
    OpenTeammateContainer,
    UnlockChallenge,
    PlayMagicShader,
    StopMagicShader,
    SetBroadcastState,
    SetTalkingActivatorActor,
    ForceTerminalBack,
    ShowCaravanMenu,
    PlayBink,
}

/// Ce que le moteur sait faire de la fonction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// Tenue : elle fait ce que le jeu attend d'elle.
    Kept,
    /// Reconnue seulement. Rend 0 et se signale une fois, jamais à chaque image.
    ///
    /// Le texte dit ce qui manque, pas que « ce n'est pas implémenté » : c'est ce qui permet de
    /// lire la liste des manques comme une liste de tâches.
    Pending(&'static str),
}

/// Nom écrit dans les scripts -> fonction, et ce que le moteur en fait.
///
/// L'ordre est celui de la fréquence mesurée, pour que la liste se lise comme le classement
/// qu'elle est. Les alias du jeu (`GetQR` pour `GetQuestRunning`, `IMod` pour
/// `ApplyImageSpaceModifier`) figurent à côté de leur forme longue : le plugin emploie les deux.
const TABLE: &[(&str, Func, Support)] = &[
    // Quêtes.
    ("setobjectivedisplayed", Func::SetObjectiveDisplayed, Support::Kept),
    ("setobjectivecompleted", Func::SetObjectiveCompleted, Support::Kept),
    ("setstage", Func::SetStage, Support::Kept),
    ("getobjectivecompleted", Func::GetObjectiveCompleted, Support::Kept),
    ("getobjectivedisplayed", Func::GetObjectiveDisplayed, Support::Kept),
    ("getstage", Func::GetStage, Support::Kept),
    ("getstagedone", Func::GetStageDone, Support::Kept),
    ("startquest", Func::StartQuest, Support::Kept),
    ("stopquest", Func::StopQuest, Support::Kept),
    ("completequest", Func::CompleteQuest, Support::Kept),
    ("getquestrunning", Func::GetQuestRunning, Support::Kept),
    ("getqr", Func::GetQuestRunning, Support::Kept),
    ("getquestcompleted", Func::GetQuestCompleted, Support::Kept),
    ("setquestdelay", Func::SetQuestDelay, Support::Kept),
    ("completeallobjectives", Func::CompleteAllObjectives, Support::Kept),
    // Le monde.
    ("activate", Func::Activate, Support::Kept),
    ("getself", Func::GetSelf, Support::Kept),
    ("this", Func::GetSelf, Support::Kept),
    ("getactionref", Func::GetActionRef, Support::Kept),
    ("getactivatorref", Func::GetActionRef, Support::Kept),
    ("isactionref", Func::IsActionRef, Support::Kept),
    ("getlinkedref", Func::GetLinkedRef, Support::Kept),
    ("getparentref", Func::GetParentRef, Support::Kept),
    ("enable", Func::Enable, Support::Kept),
    ("disable", Func::Disable, Support::Kept),
    ("getdisabled", Func::GetDisabled, Support::Kept),
    ("markfordelete", Func::MarkForDelete, Support::Kept),
    ("getisid", Func::GetIsID, Support::Kept),
    ("getincell", Func::GetInCell, Support::Kept),
    ("getinworldspace", Func::GetInWorldspace, Support::Kept),
    ("isinlist", Func::IsInList, Support::Kept),
    ("addformtoformlist", Func::AddFormToFormList, Support::Kept),
    ("getdistance", Func::GetDistance, Support::Kept),
    ("isininterior", Func::IsInInterior, Support::Kept),
    ("getpos", Func::GetPos, Support::Kept),
    ("setpos", Func::SetPos, Support::Kept),
    ("moveto", Func::MoveTo, Support::Kept),
    // Le joueur.
    ("showmessage", Func::ShowMessage, Support::Kept),
    ("message", Func::ShowMessage, Support::Kept),
    ("messagebox", Func::MessageBox, Support::Kept),
    ("getbuttonpressed", Func::GetButtonPressed, Support::Kept),
    ("rewardxp", Func::RewardXP, Support::Kept),
    ("rewardkarma", Func::RewardKarma, Support::Kept),
    ("addreputation", Func::AddReputation, Support::Kept),
    ("setreputation", Func::SetReputation, Support::Kept),
    ("getreputation", Func::GetReputation, Support::Kept),
    ("additem", Func::AddItem, Support::Kept),
    ("removeitem", Func::RemoveItem, Support::Kept),
    ("getitemcount", Func::GetItemCount, Support::Kept),
    ("addnote", Func::AddNote, Support::Kept),
    ("removenote", Func::RemoveNote, Support::Kept),
    ("gethasnote", Func::GetHasNote, Support::Kept),
    ("resethealth", Func::ResetHealth, Support::Kept),
    ("showmap", Func::ShowMap, Support::Kept),
    ("forceactivequest", Func::ForceActiveQuest, Support::Kept),
    ("addtopic", Func::AddTopic, Support::Kept),
    ("setquestobject", Func::SetQuestObject, Support::Kept),
    ("setpccanusepowerarmor", Func::SetPCCanUsePowerArmor, Support::Kept),
    ("cleardestruction", Func::ClearDestruction, Support::Kept),
    ("drop", Func::Drop, Support::Kept),
    ("forcesave", Func::AutoSave, Support::Kept),
    ("addachievement", Func::AddAchievement, Support::Pending("pas de succès")),
    ("setinchargen", Func::SetInCharGen, Support::Kept),
    ("disableplayercontrols", Func::DisablePlayerControls, Support::Kept),
    ("enableplayercontrols", Func::EnablePlayerControls, Support::Kept),
    ("getplayercontrolsdisabled", Func::GetPlayerControlsDisabled, Support::Kept),
    ("getplayerlevel", Func::GetPlayerLevel, Support::Kept),
    ("getlevel", Func::GetPlayerLevel, Support::Kept),
    // Temps et hasard.
    ("getsecondspassed", Func::GetSecondsPassed, Support::Kept),
    ("gamedayspassed", Func::GameDaysPassed, Support::Kept),
    ("getcurrenttime", Func::GetCurrentTime, Support::Kept),
    ("getdayofweek", Func::GetDayOfWeek, Support::Kept),
    ("getrandompercent", Func::GetRandomPercent, Support::Kept),
    // Arithmétique et réglages.
    ("abs", Func::Abs, Support::Kept),
    ("getgamesetting", Func::GetGameSetting, Support::Kept),
    ("getgs", Func::GetGameSetting, Support::Kept),
    ("getglobalvalue", Func::GetGlobalValue, Support::Kept),
    ("setglobalvalue", Func::SetGlobalValue, Support::Kept),
    // Reconnues seulement.
    ("setenemy", Func::SetEnemy, Support::Kept),
    ("setally", Func::SetAlly, Support::Kept),
    ("startcombat", Func::StartCombat, Support::Kept),
    ("stopcombat", Func::StopCombat, Support::Kept),
    ("getdead", Func::GetDead, Support::Kept),
    ("gethealthpercentage", Func::GetHealthPercentage, Support::Kept),
    ("kill", Func::Kill, Support::Kept),
    ("resurrect", Func::Resurrect, Support::Kept),
    ("sendassaultalarm", Func::SendAssaultAlarm, Support::Kept),
    ("setrestrained", Func::SetRestrained, Support::Kept),
    ("setactorsai", Func::SetActorsAI, Support::Kept),
    ("setrumble", Func::SetRumble, Support::Kept),
    ("getinfaction", Func::GetInFaction, Support::Kept),
    // Tenues pour le joueur seulement, dont la fiche existe ; un PNJ répond 0.
    ("setav", Func::SetAV, Support::Kept),
    ("setactorvalue", Func::SetAV, Support::Kept),
    ("getav", Func::GetAV, Support::Kept),
    ("getactorvalue", Func::GetAV, Support::Kept),
    ("getbaseav", Func::GetBaseAV, Support::Kept),
    ("getbaseactorvalue", Func::GetBaseAV, Support::Kept),
    ("modav", Func::ModAV, Support::Kept),
    ("modactorvalue", Func::ModAV, Support::Kept),
    ("restoreav", Func::RestoreAV, Support::Kept),
    ("restoreactorvalue", Func::RestoreAV, Support::Kept),
    ("damageav", Func::DamageActorValue, Support::Kept),
    ("playgroup", Func::PlayGroup, Support::Kept),
    ("playidle", Func::PlayIdle, Support::Kept),
    ("playsound", Func::PlaySound, Support::Kept),
    ("playsound3d", Func::PlaySound3D, Support::Kept),
    ("playmusic", Func::PlayMusic, Support::Kept),
    ("swaptexture", Func::SwapTexture, Support::Kept),
    ("setsecuritronexpression", Func::SetSecuritronExpression, Support::Kept),
    ("setsecexp", Func::SetSecuritronExpression, Support::Kept),
    ("exitgame", Func::ExitGame, Support::Kept),
    ("setdestroyed", Func::SetDestroyed, Support::Kept),
    ("setopenstate", Func::SetOpenState, Support::Kept),
    ("applyimagespacemodifier", Func::ApplyImageSpaceModifier, Support::Kept),
    ("imod", Func::ApplyImageSpaceModifier, Support::Kept),
    ("removeimagespacemodifier", Func::RemoveImageSpaceModifier, Support::Kept),
    ("rimod", Func::RemoveImageSpaceModifier, Support::Kept),
    ("isimagespaceactive", Func::IsImagespaceActive, Support::Kept),
    ("removeme", Func::RemoveMe, Support::Kept),
    ("evp", Func::EVP, Support::Kept),
    ("showbartermenu", Func::ShowBarterMenu, Support::Kept),
    ("showrecipemenu", Func::ShowRecipeMenu, Support::Kept),
    ("setactoralpha", Func::SetActorAlpha, Support::Kept),
    ("saa", Func::SetActorAlpha, Support::Kept),
    ("pushactoraway", Func::PushActorAway, Support::Kept),
    ("pipboyradio", Func::PipBoyRadio, Support::Kept),
    ("pipboyradiooff", Func::PipBoyRadioOff, Support::Kept),
    ("resetquest", Func::ResetQuest, Support::Kept),
    ("forceflee", Func::ForceFlee, Support::Kept),
    ("startradioconversation", Func::StartRadioConversation, Support::Kept),
    ("detonateplacedexplosives", Func::DetonatePlacedExplosives, Support::Kept),
    ("fireweapon", Func::FireWeapon, Support::Kept),
    ("useweapon", Func::UseWeapon, Support::Kept),
    ("additemtoleveledlist", Func::AddItemToLeveledList, Support::Kept),
    ("incrementscriptedchallenge", Func::IncrementScriptedChallenge, Support::Kept),
    ("removerecurringfromchallenge", Func::RemoveRecurringFromChallenge, Support::Kept),
    ("getpcmiscstat", Func::GetPcMiscStat, Support::Kept),
    ("modpcmiscstat", Func::ModPcMiscStat, Support::Kept),
    ("showrepairmenu", Func::ShowRepairMenu, Support::Kept),
    ("getreputationthreshold", Func::GetReputationThreshold, Support::Kept),
    ("setlevel", Func::SetLevel, Support::Kept),
    ("say", Func::Say, Support::Kept),
    ("sayto", Func::SayTo, Support::Kept),
    // Les plus appelées de celles que le moteur ignorait encore complètement. Les nommer ne les
    // implémente pas — mais un appel *reconnu* et un appel *inconnu* ne veulent pas dire la même
    // chose : le premier attend un sous-système qui n'existe pas, le second dit qu'on n'a pas
    // compris le jeu. Sans cette distinction, la liste des vraies inconnues reste illisible.
    ("addscriptpackage", Func::AddScriptPackage, Support::Kept),
    ("removescriptpackage", Func::RemoveScriptPackage, Support::Kept),
    ("resetai", Func::ResetAI, Support::Kept),
    ("addtofaction", Func::AddToFaction, Support::Kept),
    ("removefromfaction", Func::RemoveFromFaction, Support::Kept),
    ("placeatme", Func::PlaceAtMe, Support::Kept),
    ("placeleveledactoratme", Func::PlaceAtMe, Support::Kept),
    ("look", Func::Look, Support::Kept),
    ("stoplook", Func::StopLook, Support::Kept),
    ("unlock", Func::Unlock, Support::Kept),
    ("lock", Func::Lock, Support::Kept),
    ("getlocked", Func::GetLocked, Support::Kept),
    ("getlocklevel", Func::GetLockLevel, Support::Kept),
    ("getopenstate", Func::GetOpenState, Support::Kept),
    ("removealltypeditems", Func::RemoveAllTypedItems, Support::Kept),
    ("removeallitems", Func::RemoveAllItems, Support::Kept),
    ("equipitem", Func::EquipItem, Support::Kept),
    ("unequipitem", Func::UnequipItem, Support::Kept),
    ("entertrigger", Func::EnterTrigger, Support::Kept),
    ("setactorrefessential", Func::SetActorRefEssential, Support::Kept),
    ("setactorfullname", Func::SetActorFullName, Support::Kept),
    ("setangle", Func::SetAngle, Support::Kept),
    ("rotate", Func::Rotate, Support::Kept),
    ("setweather", Func::ForceWeather, Support::Kept),
    ("sw", Func::ForceWeather, Support::Kept),
    ("forceweather", Func::ForceWeather, Support::Kept),
    ("fw", Func::ForceWeather, Support::Kept),
    ("releaseweatheroverride", Func::ReleaseWeather, Support::Kept),
    ("rwo", Func::ReleaseWeather, Support::Kept),
    ("autosave", Func::AutoSave, Support::Kept),
    ("ispcsleeping", Func::IsPcSleeping, Support::Kept),
    ("wakeuppc", Func::WakeUpPc, Support::Kept),
    ("showsleepwaitmenu", Func::ShowSleepWaitMenu, Support::Kept),
    ("setpcsleephours", Func::SetPcSleepHours, Support::Kept),
    ("systemsave", Func::AutoSave, Support::Kept),
    ("resetinventory", Func::ResetInventory, Support::Kept),
    ("setplayertagskill", Func::SetPlayerTagSkill, Support::Kept),
    ("dispelallspells", Func::DispelAllSpells, Support::Kept),
    ("dispel", Func::Dispel, Support::Kept),
    ("additemhealthpercent", Func::AddItemHealthPercent, Support::Kept),
    ("dropme", Func::DropMe, Support::Kept),
    // Le jeu estompe celui qui part et celui qui arrive ; ici il change de place d'un coup.
    ("movetofade", Func::MoveTo, Support::Kept),
    ("movetomarkerwithfade", Func::MoveTo, Support::Kept),
    ("ignorecrime", Func::IgnoreCrime, Support::Kept),
    ("killactor", Func::KillActor, Support::Kept),
    ("stopcombatalarmonactor", Func::StopCombatAlarmOnActor, Support::Kept),
    ("setunconscious", Func::SetUnconscious, Support::Kept),
    ("getunconscious", Func::GetUnconscious, Support::Kept),
    ("getknockedstate", Func::GetKnockedState, Support::Kept),
    ("forceav", Func::ForceAV, Support::Kept),
    ("forceactorvalue", Func::ForceAV, Support::Kept),
    ("setplayerteammate", Func::SetPlayerTeammate, Support::Kept),
    ("startconversation", Func::StartConversation, Support::Kept),
    ("addperk", Func::AddPerk, Support::Kept),
    ("removeperk", Func::RemovePerk, Support::Kept),
    ("hasperk", Func::HasPerk, Support::Kept),
    ("removespell", Func::RemoveSpell, Support::Kept),
    ("cios", Func::CastImmediateOnSelf, Support::Kept),
    ("castimmediateonself", Func::CastImmediateOnSelf, Support::Kept),
    ("damageactorvalue", Func::DamageActorValue, Support::Kept),
    ("addspell", Func::AddSpell, Support::Kept),
    ("getxpfornextlevel", Func::GetXPForNextLevel, Support::Kept),
    ("addtagskills", Func::AddTagSkills, Support::Kept),
    ("addspecialpoints", Func::AddSpecialPoints, Support::Kept),
    ("setspecialpoints", Func::SetSpecialPoints, Support::Kept),
    ("resetxp", Func::ResetXP, Support::Kept),
    ("showallmapmarkers", Func::ShowAllMapMarkers, Support::Kept),
    ("tmm", Func::ShowAllMapMarkers, Support::Kept),
    ("enablefasttravel", Func::EnableFastTravel, Support::Kept),
    ("showwarning", Func::ShowWarning, Support::Kept),
    ("addreputationexact", Func::AddReputationExact, Support::Kept),
    ("removereputation", Func::RemoveReputation, Support::Kept),
    ("setfactionrank", Func::SetFactionRank, Support::Kept),
    ("removefromallfactions", Func::RemoveFromAllFactions, Support::Kept),
    ("setpcenemyoffaction", Func::SetPCEnemyOfFaction, Support::Kept),
    ("clearfactionplayerenemyflag", Func::ClearFactionPlayerEnemyFlag, Support::Kept),
    ("getpcenemyoffaction", Func::GetPCEnemyOfFaction, Support::Kept),
    ("setownership", Func::SetOwnership, Support::Kept),
    ("setcellownership", Func::SetCellOwnership, Support::Kept),
    ("clearownership", Func::ClearOwnership, Support::Kept),
    ("sendtrespassalarm", Func::SendTrespassAlarm, Support::Kept),
    ("getdetected", Func::GetDetected, Support::Kept),
    ("issneaking", Func::IsSneaking, Support::Kept),
    // `Do` ouvre une boucle `do … while` de NVSE, que l'analyseur ne reconnaît pas encore et
    // traite comme un appel. La nommer ici évite qu'elle passe pour une fonction manquante — mais
    // c'est bien l'analyseur qu'il faudra étendre, pas cette table.
    ("damageobject", Func::DamageObject, Support::Kept),
    ("do", Func::DamageObject, Support::Kept),
    // Le réveil chez Doc Mitchell : ce que la quête VCG01 appelle, et qui n'a de sens qu'une
    // fois les dialogues et les meubles en place.
    ("iscurrentfurnitureref", Func::IsCurrentFurnitureRef, Support::Kept),
    ("istalking", Func::IsTalking, Support::Kept),
    ("isplayertagskill", Func::IsPlayerTagSkill, Support::Kept),
    ("getissex", Func::GetIsSex, Support::Kept),
    ("sexchange", Func::SexChange, Support::Kept),
    ("getplayername", Func::GetPlayerName, Support::Kept),
    ("showracemenu", Func::ShowRaceMenu, Support::Kept),
    ("showlovetestermenuparams", Func::ShowLoveTesterMenu, Support::Kept),
    ("showlovetestermenu", Func::ShowLoveTesterMenu, Support::Kept),
    ("settagskills", Func::SetTagSkills, Support::Kept),
    ("showtraitmenu", Func::ShowTraitMenu, Support::Kept),
    ("sethardcore", Func::SetHardcore, Support::Kept),
    ("ishardcore", Func::IsHardcore, Support::Kept),
    ("gethardcore", Func::IsHardcore, Support::Kept),
    ("isweaponout", Func::IsWeaponOut, Support::Kept),
    ("getweaponanimtype", Func::GetWeaponAnimType, Support::Kept),
    ("getequipped", Func::GetEquipped, Support::Kept),
    ("getweaponhealthperc", Func::GetWeaponHealthPerc, Support::Kept),
    ("setweaponhealthperc", Func::SetWeaponHealthPerc, Support::Kept),
    ("modweaponhealthperc", Func::ModWeaponHealthPerc, Support::Kept),
    ("getisreference", Func::GetIsReference, Support::Kept),
    ("isincombat", Func::IsInCombat, Support::Kept),
    ("getcombattarget", Func::GetCombatTarget, Support::Kept),
    ("getinsamecell", Func::GetInSameCell, Support::Kept),
    ("isplayerinregion", Func::IsPlayerInRegion, Support::Kept),
    ("getiscurrentpackage", Func::GetIsCurrentPackage, Support::Kept),
    ("getcurrentaipackage", Func::GetCurrentAIPackage, Support::Kept),
    ("hasmagiceffect", Func::HasMagicEffect, Support::Kept),
    ("isspelltarget", Func::IsSpellTarget, Support::Kept),
    ("getdestroyed", Func::GetDestroyed, Support::Kept),
    ("getdestructionstage", Func::GetDestructionStage, Support::Kept),
    ("iskiller", Func::IsKiller, Support::Kept),
    ("getsitting", Func::GetSitting, Support::Kept),
    ("getsleeping", Func::GetSleeping, Support::Kept),
    ("getdeadcount", Func::GetDeadCount, Support::Kept),
    ("getisalerted", Func::GetIsAlerted, Support::Kept),
    ("setalert", Func::SetAlert, Support::Kept),
    ("getplayerteammate", Func::GetPlayerTeammate, Support::Kept),
    ("gettalkedtopc", Func::GetTalkedToPC, Support::Kept),
    ("getfactionrelation", Func::GetFactionRelation, Support::Kept),
    ("getactorfactionplayerenemy", Func::GetActorFactionPlayerEnemy, Support::Kept),
    ("getpcissex", Func::GetPCIsSex, Support::Kept),
    ("isweaponinlist", Func::IsWeaponInList, Support::Kept),
    ("hasloaded3d", Func::HasLoaded3D, Support::Kept),
    ("getlos", Func::GetLOS, Support::Kept),
    ("getrestrained", Func::GetRestrained, Support::Kept),
    ("setghost", Func::SetGhost, Support::Kept),
    ("setessential", Func::SetEssential, Support::Kept),
    ("getcontainer", Func::GetContainer, Support::Kept),
    ("getcontainerinventorycount", Func::GetContainerInventoryCount, Support::Kept),
    ("getiscreaturetype", Func::GetIsCreatureType, Support::Kept),
    ("iswin32", Func::IsWin32, Support::Kept),
    ("isdlcinstalled", Func::IsDLCInstalled, Support::Kept),
    // Les mêmes sous un autre nom, et ce qui n'a pas de sens ici : les consoles, la mémoire.
    ("getqc", Func::GetQuestCompleted, Support::Kept),
    ("resurrectactor", Func::Resurrect, Support::Kept),
    ("evaluatepackage", Func::EVP, Support::Kept),
    ("scaonactor", Func::StopCombatAlarmOnActor, Support::Kept),
    ("isps3", Func::IsConsole, Support::Kept),
    ("isxbox", Func::IsConsole, Support::Kept),
    ("pcb", Func::PurgeCellBuffers, Support::Kept),
    ("purgecellbuffers", Func::PurgeCellBuffers, Support::Kept),
    ("isanimplaying", Func::IsAnimPlaying, Support::Pending("une séquence passe pour finie dès qu'elle commence")),
    ("getchallengecompleted", Func::GetChallengeCompleted, Support::Kept),
    ("getcasinowinningslevel", Func::GetCasinoWinningsLevel, Support::Kept),
    ("showblackjackmenuparams", Func::ShowBlackjackMenu, Support::Kept),
    ("showslotmachinemenuparams", Func::ShowSlotMachineMenu, Support::Kept),
    ("showroulettemenuparams", Func::ShowRouletteMenu, Support::Kept),
    ("menumode", Func::MenuMode, Support::Pending("les scripts ne tournent pas sous un menu")),
    ("sifh", Func::SetIgnoreFriendlyHits, Support::Kept),
    ("setignorefriendlyhits", Func::SetIgnoreFriendlyHits, Support::Kept),
    ("openteammatecontainer", Func::OpenTeammateContainer, Support::Kept),
    ("setcombatstyle", Func::SetCombatStyle, Support::Kept),
    ("setcs", Func::SetCombatStyle, Support::Kept),
    ("unlockchallenge", Func::UnlockChallenge, Support::Kept),
    ("pms", Func::PlayMagicShader, Support::Kept),
    ("sms", Func::StopMagicShader, Support::Kept),
    ("playmagicshadervisuals", Func::PlayMagicShader, Support::Kept),
    ("stopmagicshadervisuals", Func::StopMagicShader, Support::Kept),
    ("setbroadcaststate", Func::SetBroadcastState, Support::Kept),
    ("settalkingactivatoractor", Func::SetTalkingActivatorActor, Support::Kept),
    ("forceterminalback", Func::ForceTerminalBack, Support::Kept),
    ("showcaravanmenu", Func::ShowCaravanMenu, Support::Pending("pas de Caravane")),
    ("playbink", Func::PlayBink, Support::Pending("les films ne se lancent pas depuis un script")),
];

/// Le dictionnaire des fonctions, construit une fois.
///
/// Construit plutôt que parcouru : le lieur interroge cette table une fois par nom rencontré dans
/// les 100 812 lignes du jeu, et un balayage linéaire de la centaine d'entrées y coûterait des
/// millions de comparaisons pour rien.
pub struct Vocabulary {
    by_name: HashMap<&'static str, (Func, Support)>,
}

impl Default for Vocabulary {
    fn default() -> Self {
        Self {
            by_name: TABLE.iter().map(|&(name, func, support)| (name, (func, support))).collect(),
        }
    }
}

impl Vocabulary {
    /// Cherche une fonction par son nom, quelle qu'en soit la casse.
    ///
    /// Le jeu écrit `SetStage`, `setstage` et `SETSTAGE` dans le même fichier.
    pub fn look_up(&self, name: &str) -> Option<(Func, Support)> {
        self.by_name.get(name.to_ascii_lowercase().as_str()).copied()
    }
}

impl Func {
    /// Le nom sous lequel signaler la fonction, dans sa graphie longue.
    pub fn label(self) -> &'static str {
        TABLE.iter().find(|&&(_, f, _)| f == self).map(|&(n, _, _)| n).unwrap_or("?")
    }

    /// Ce que le moteur sait faire de la fonction.
    ///
    /// Le balayage linéaire ne coûte rien : la machine n'interroge cette table qu'au moment de
    /// signaler un manque, une seule fois par fonction et par partie.
    pub fn support(self) -> Support {
        TABLE
            .iter()
            .find(|&&(_, f, _)| f == self)
            .map(|&(_, _, s)| s)
            .unwrap_or(Support::Pending("fonction inconnue du moteur"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_function_whatever_its_case() {
        let vocabulary = Vocabulary::default();
        let (func, support) = vocabulary.look_up("SetStage").expect("SetStage");
        assert_eq!(func, Func::SetStage);
        assert_eq!(support, Support::Kept);
        assert_eq!(vocabulary.look_up("SETSTAGE").map(|(f, _)| f), Some(Func::SetStage));
        assert_eq!(vocabulary.look_up("setstage").map(|(f, _)| f), Some(Func::SetStage));
    }

    /// `GetQR` et `GetQuestRunning` sont la même fonction, et le plugin emploie les deux.
    #[test]
    fn an_alias_leads_to_the_same_function() {
        let vocabulary = Vocabulary::default();
        assert_eq!(vocabulary.look_up("GetQR").map(|(f, _)| f), Some(Func::GetQuestRunning));
        assert_eq!(vocabulary.look_up("GetQuestRunning").map(|(f, _)| f), Some(Func::GetQuestRunning));
        assert_eq!(vocabulary.look_up("IMod").map(|(f, _)| f), Some(Func::ApplyImageSpaceModifier));
    }

    #[test]
    fn a_word_that_is_not_a_function_is_not_one() {
        let vocabulary = Vocabulary::default();
        // Trois arguments que le décompte brut confondait avec des appels.
        assert!(vocabulary.look_up("Forward").is_none());
        assert!(vocabulary.look_up("GS01").is_none());
        assert!(vocabulary.look_up("Variable01").is_none());
    }

    /// Une fonction seulement reconnue doit dire *ce qui* manque, pas qu'elle manque.
    #[test]
    fn a_pending_function_says_what_is_missing() {
        let vocabulary = Vocabulary::default();
        let Some((_, Support::Pending(reason))) = vocabulary.look_up("AddAchievement") else {
            panic!("AddAchievement ne devrait pas être tenue sans succès à décerner");
        };
        assert!(!reason.is_empty());
    }

    #[test]
    fn every_function_can_name_itself() {
        for &(_, func, _) in TABLE {
            assert_ne!(func.label(), "?", "{func:?} doit savoir se nommer");
        }
    }
}
