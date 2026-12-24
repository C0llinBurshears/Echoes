//! Echoes: a time loop. Every run is recorded, dying puts the world back as it was, and each
//! earlier run is played back by a copy of the player that does the same things at the same moments.
mod game;
mod model;
mod world;

use mod_api::*;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const ID: &str = "echoes";
const KEYS: [(&str, &str, u8); 3] = [
    ("checkpoint", "key.keyboard.k", 1),
    ("visibility", "key.keyboard.j", 2),
    ("end", "key.keyboard.unknown", 4),
];

#[derive(Default)]
struct Echoes {
    state: Mutex<game::State>,
    /// Keys pressed in the window, for the server thread of the same game to act on.
    pressed: AtomicU8,
}

impl Echoes {
    /// For the hooks that run the loop.
    fn state(&self) -> MutexGuard<'_, game::State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// For the hooks that record. The lock is held only while a copy is acting, on this same thread, so
    /// failing to take it means the moment is a copy's doing and must not be recorded again.
    fn recording(&self) -> Option<MutexGuard<'_, game::State>> {
        let s = match self.state.try_lock() {
            Ok(s) => s,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        s.playing().then_some(s)
    }
}

#[mod_api::horizon_mod]
impl Hooks for Echoes {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        self.state().tickets = Some(r.register_ticket_controller_with_footprint("echoes:copies", false, TicketFootprint::Compact1x1));
        for (id, key, _) in KEYS {
            r.register_key_mapping(
                KeyRegistration::new(id, key)
                    .label(&format!("key.echoes.{id}"))
                    .category("key.category.echoes")
                    .context(KeyConflictContext::InGame),
            );
        }
    }

    fn client_tick_post(&self, host: &mut dyn ClientHost, _: &mut ClientTickPostEvent) {
        for (id, _, bit) in KEYS {
            if host.consume_click(ID, id) {
                self.pressed.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }

    fn register_commands(&self, _: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        event.commands.extend(game::COMMANDS.into_iter().map(Command::new));
    }

    fn run_mod_command(&self, host: &mut dyn ServerHost, event: &mut RunModCommandEvent<'_>) -> Flow {
        if event.command.literals.first().map(String::as_str) != Some("echo") {
            return Flow::Continue;
        }
        let word = event.command.literals.get(1).cloned().unwrap_or_default();
        let extra = event.command.literals.get(2).cloned();
        let name = match event.command.argument("name").or_else(|| event.command.argument("number")) {
            Some(CommandArgumentValue::String(s)) => Some(s.clone()),
            Some(CommandArgumentValue::Integer(n)) => Some(n.to_string()),
            _ => extra,
        };
        self.state().command(host, event.command.player(), &word, name.as_deref());
        Flow::Cancel
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        match event.phase {
            ServerTickPhase::ServerTickStart { world_running: true } => self.state().tick_start(host),
            ServerTickPhase::ServerTickEnd { .. } => {
                let pressed = self.pressed.swap(0, Ordering::Relaxed);
                self.state().tick_end(host, pressed);
            }
            _ => {}
        }
    }

    fn level_tick_post(&self, host: HostSide<'_>, event: &mut LevelTickPostEvent) {
        if let HostSide::Server(host) = host {
            self.state().level_tick(host, event.level);
        }
    }

    fn player_tick_post(&self, host: HostSide<'_>, event: &mut PlayerTickPostEvent) {
        if let HostSide::Server(host) = host
            && let Some(mut s) = self.recording()
        {
            s.record_player(host, event.player);
        }
    }

    fn block_changed_by(&self, level: &dyn LevelHost, event: &mut BlockChangedByEvent<'_>) {
        let pos = [event.pos.x, event.pos.y, event.pos.z];
        world::changed(|| Some(world::Change {
            dim: game::dim_of(event.dimension)?,
            pos,
            old: event.old,
            data: event.old_block_entity.clone(),
        }));
        let mine = match event.cause {
            BlockChangeCause::Player { uuid } => Some(*uuid),
            // A falling block and a wither do it again by themselves.
            BlockChangeCause::Entity { kind, .. } if kind != "minecraft:falling_block" && kind != world::WITHER => None,
            BlockChangeCause::Explosion { kind, .. } if !kind.as_deref().is_some_and(|k| k.contains("wither") || k.contains("crystal")) => None,
            _ => return,
        };
        let Some(mut s) = self.recording() else { return };
        let Some(state) = level.state_string(event.new) else { return };
        match mine {
            Some(uuid) if s.is_owner(uuid) => s.record_block(event.dimension, pos, &state),
            Some(_) => {}
            None => s.record_ruin(event.dimension, pos, &state),
        }
    }

    fn player_container_open(&self, host: &mut dyn ServerHost, event: &mut PlayerContainerOpenEvent<'_>) {
        if let Some(pos) = event.pos
            && let Some(mut s) = self.recording()
            && let Some(level) = host.level(event.dimension)
            && let Some(dim) = model::dim_index(event.dimension)
        {
            s.note_box(host, level, dim, pos);
        }
    }

    fn entity_interact(&self, host: HostSide<'_>, event: &mut EntityInteractEvent<'_>) -> Option<InteractionResult> {
        if let HostSide::Server(host) = host
            && let Some(mut s) = self.recording()
        {
            s.touched(host, event.entity as u32);
        }
        None
    }

    // Last, to hear the drops as every other mod left them.
    #[listener(priority = -2147483648)]
    fn block_drops(&self, _: &dyn LevelHost, event: &mut BlockDropsEvent<'_>) -> Flow {
        if let Some(uuid) = event.breaker
            && let Some(mut s) = self.recording()
            && s.is_owner(uuid)
        {
            s.record_drops(event.dimension, event.drops);
        }
        Flow::Continue
    }

    #[listener(priority = -2147483648)]
    fn item_toss(&self, host: &mut dyn ServerHost, event: &mut ItemTossEvent) -> Flow {
        if let Some(mut s) = self.recording()
            && s.is_owner(event.player)
        {
            s.record_toss(host, event.item);
        }
        Flow::Continue
    }

    fn item_picked_up_post(&self, host: &mut dyn ServerHost, event: &mut ItemPickedUpPostEvent<'_>) {
        if let Some(mut s) = self.recording()
            && s.is_owner(event.player)
        {
            let at = event.item.entity().position(host);
            s.record_pickup(host, at, event.original, event.remaining.as_ref());
        }
    }

    fn item_picked_up_partial(&self, host: &mut dyn ServerHost, event: &mut ItemPickedUpPartialEvent<'_>) {
        if let Some(mut s) = self.recording()
            && s.is_owner(event.player)
        {
            s.record_pickup(host, None, event.original, event.remaining.as_ref());
        }
    }

    fn living_damage_post(&self, _: &mut dyn LevelRandomHost, event: &mut LivingDamagePostEvent<'_>) {
        if let Some(mut s) = self.recording() {
            s.record_hit(event.entity, event.kind, event.source.causing, event.container.health_damage());
        }
    }

    fn projectile_launch(&self, host: &mut dyn ServerHost, event: &mut ProjectileLaunchEvent<'_>) {
        if let Some(mut s) = self.recording()
            && event.player.is_none_or(|p| s.is_owner(p))
        {
            s.record_shot(host, event.entity, event.kind, event.player.is_some());
        }
    }

    fn end_crystal_destroyed(&self, _: &mut dyn ServerHost, event: &mut EndCrystalDestroyedEvent) {
        if let Some(mut s) = self.recording() {
            s.record_event(model::Event::Crystal { pos: event.pos });
        }
    }

    fn player_arm_swing(&self, _: &mut dyn ServerHost, event: &mut PlayerArmSwingEvent<'_>) {
        if let Some(mut s) = self.recording()
            && s.is_owner(event.player)
        {
            s.record_event(model::Event::Swing);
        }
    }

    fn entity_join_level(&self, host: &mut dyn ServerHost, event: &mut EntityJoinLevelEvent<'_>) -> Flow {
        let ok = match self.state.try_lock() {
            Ok(mut s) => s.may_join(host, event.dimension, event.entity, event.kind, event.pos, event.loaded_from_disk),
            // A copy is acting. What its deeds make, a golem or a split slime, is in the recording already; only a
            // wither is left to be built again.
            Err(_) => world::SUMMONING.load(Ordering::Relaxed) || event.kind == world::WITHER
                || host.entity(event.entity).is_none_or(|e| host.mob(e).is_none()),
        };
        if ok { Flow::Continue } else { Flow::Cancel }
    }

    fn mob_despawn(&self, _: &dyn Host, event: &mut MobDespawnEvent<'_>) {
        if let Ok(s) = self.state.try_lock()
            && s.mobs.holds(event.mob.entity().id())
        {
            *event.result = Despawn::Deny;
        }
    }

    fn mob_spawn_placement_check(&self, host: &dyn Host, event: &mut MobSpawnPlacementCheckEvent<'_>) {
        if event.default_result && event.reason == SpawnReason::Natural
            && let Ok(s) = self.state.try_lock()
            && !s.may_spawn(host, event.dimension, [f64::from(event.pos.x), f64::from(event.pos.y), f64::from(event.pos.z)])
        {
            *event.result = SpawnCheck::Fail;
        }
    }

    /// Dying ends the run instead of the player: no death screen, straight into the next loop.
    fn living_death(&self, host: &mut dyn ServerHost, event: &mut LivingDeathEvent<'_>) -> Flow {
        if event.kind == "minecraft:player"
            && let Ok(mut s) = self.state.try_lock()
            && s.player_died(host, event.entity)
        {
            return Flow::Cancel;
        }
        Flow::Continue
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedInEvent<'_>) {
        self.state().joined(host, event.player);
    }

    fn player_leaving(&self, host: &mut dyn ServerHost, event: &mut PlayerLeavingEvent<'_>) {
        self.state().left(host, event.player);
    }

    fn server_stopped(&self, _: &mut dyn ServerHost, _: &mut ServerStoppedEvent) {
        self.state().forget();
    }
}
