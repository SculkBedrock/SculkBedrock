//! 手持物品的"持续使用"生命周期：进入使用 → 每咽一口结算 → 松手收尾。
//!
//! Sustained held-item use: enter the use, settle each swallowed bite, wrap up when
//! the button is released.
//!
//! 首版只落地**食物**这一条使用路径（`minecraft:food`）：
//! - 进入使用：网络层把 `InventoryTransaction(ITEM_USE, 右键空气/方块)` 翻译成
//!   [`StartItemUseRequest`]；游戏侧校验手持槽位与物品一致后挂上 [`UsingItemState`]，
//!   并下发 `USING_ITEM` actor flag——**连贯的咀嚼动作与循环音由客户端自己演**
//!   （参考实现的 `setLastUseTick` / `removeLastUseTick` 就是开关这一位），服务端
//!   不再按口造 `random.eat`，否则会与之重叠。
//!   饱食度不在这里把关：吃饱了按住也照样嚼（结算时 `can_eat` 才决定吃不吃得下），
//!   否则中途吃饱就会像现在这样突然静音。
//! - 咽下一口：客户端发 `EntityEvent(FEED)`，`data = (物品数值 id << 16)`，这是唯一
//!   的结算入口（[`ItemBiteEvent`]）。按住不放时 FEED 会持续到来（实测约 200ms 一个），
//!   所以计时够才结算、结算后**重开计时**，洪泛也吃不快。
//! - 收尾：`ITEM_RELEASE` 只代表"停止使用"（[`ReleaseItemUseRequest]`），永不结算，
//!   只清计时并把 `USING_ITEM` 关掉，同时回推权威手持物品以收敛客户端的本地预测。
//! - 结算内容：恢复饥饿/饱和度（[`crate::hunger::feed_player`]）、扣 1 个物品、按
//!   `using_converts_to` 返还容器（蘑菇煲 → 碗），同步槽位、手持副本与饥饿属性，
//!   并按参考实现每件咽下的食物补一个 [`SoundCue::Burp`]（`random.burp`，走 0x56
//!   具名音效通道）。
//!
//! 时长与营养都取自数据（`ItemComponentTable::use_duration_ticks` / `minecraft:food`），
//! 不是常量：食物普遍 32 tick，但蜂蜜瓶 40、干海带 16；且现代定义把时长放进
//! `minecraft:use_modifiers`（单位秒），旧定义直接写 tick，两种形态由包加载层合并。
//! 新增持续使用（盾牌格挡、弓蓄力、药水饮用）只需在 [`UseProfile::resolve`] 加一条
//! 组件分支并在 [`settle_use`] 分派，事件、计时、取消与同步路径全部复用。
//!
//! The first cut lands only the **food** path (`minecraft:food`):
//! - start: the network layer translates `InventoryTransaction(ITEM_USE)` into
//!   [`StartItemUseRequest`]; the game side validates the held slot and whether the
//!   player may still eat, then attaches [`UsingItemState`]. Timing is
//!   server-authoritative; the client only animates and may release early.
//! - end: the client sends `ITEM_RELEASE(consume)` when a meal finishes and
//!   `ITEM_RELEASE(release)` when the button is let go early;
//!   [`ReleaseItemUseRequest`] drives settlement or cancellation.
//! - settlement: hunger/saturation restore ([`crate::hunger::feed_player`]), one item
//!   consumed, `using_converts_to` container returned (stew → bowl), then slot, held
//!   copy and hunger attributes sync; presentation uses [`SoundCue::Eat`] /
//!   [`SoundCue::Burp`].
//!
//! Durations and nutrition both come from data (`ItemComponentTable::use_duration_ticks`
//! / `minecraft:food`), never constants: foods mostly author 32 ticks, the honey bottle
//! 40 and dried kelp 16; modern packs put the duration in `minecraft:use_modifiers`
//! (seconds) while legacy packs write ticks directly, and the pack layer merges both
//! forms. A new sustained use (shield blocking, bow charging, drinking potions) only
//! needs another branch in [`UseProfile::resolve`] plus dispatch in [`settle_use`];
//! events, timing, cancellation and sync are reused as-is.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::event::Event;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_packloader::ident::item_ident::MinecraftItemIdent;
use sc_packloader::item::component::Food;
use sc_packloader::item::ItemComponentTable;
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};

use crate::net::{
    BroadcastEntityFeed, CompleteItemUse, IntentPublisher, ItemUseMethodCue, NetworkOutbox,
    PendingConnectionFaults, PendingInventoryResync, PlaySound, SoundCue, SyncHeldItem,
    SyncHunger, SyncUsingItem, UpdateInventorySlot,
};

/// 一次 tick 的时长（服务端 20 TPS）。
///
/// One server tick (20 TPS).
const TICK: Duration = Duration::from_millis(50);

/// 释放包与服务器计时之间的容差：客户端在最后一 tick 就发包，到达时可能还差几毫秒；
/// 不放宽容差会把"刚吃完"误判成"提前松手"。
///
/// Slack between the release packet and server timing: the client sends on its final
/// tick, so arrival can be milliseconds short; without slack a just-finished meal would
/// read as an early release.
const RELEASE_TOLERANCE: Duration = Duration::from_millis(250);

/// 物品未声明 `minecraft:use_duration` 时的兜底时长（tick）。
///
/// Fallback duration in ticks when an item declares no `minecraft:use_duration`.
const DEFAULT_USE_TICKS: u32 = 32;

/// 玩家手上正在持续使用的物品（服务端权威计时，不参与同步）。
///
/// The item a player is currently using (server-authoritative timing, never
/// synchronized).
#[derive(Component, Clone, Debug)]
pub struct UsingItemState {
    /// 开始使用时的手持槽位（0..=8）。
    ///
    /// Held slot when the use started (0..=8).
    pub slot: u8,
    /// 开始使用时该槽位的物品。
    ///
    /// The stack in that slot when the use started.
    pub item_runtime_id: u16,
    /// 开始时刻。
    ///
    /// Start instant.
    pub started_at: Instant,
    /// 需要的持续时长。
    ///
    /// Required duration.
    pub required: Duration,
}

impl UsingItemState {
    /// 是否已用满所需时长（允许 [`RELEASE_TOLERANCE`] 的网络抖动）。
    ///
    /// Whether the required duration elapsed (allowing [`RELEASE_TOLERANCE`] slack).
    pub fn elapsed_enough(&self) -> bool {
        self.started_at.elapsed() + RELEASE_TOLERANCE >= self.required
    }
}

/// 开始使用手持物品（网络层解码 `ITEM_USE` 后发出）。
///
/// Start using the held item (emitted after the network layer decodes `ITEM_USE`).
#[derive(Event, Clone, Debug)]
pub struct StartItemUseRequest {
    /// 发起使用的玩家。
    ///
    /// The acting player.
    pub entity: EntityId,
    /// 快捷栏槽位。
    ///
    /// Hotbar slot.
    pub slot: u8,
    /// 客户端声称手持的物品运行时 id。
    ///
    /// Item runtime id the client claims to hold.
    pub item_runtime_id: u16,
}

/// 结束使用手持物品（网络层解码 `ITEM_RELEASE` 后发出）。
///
/// Finish using the held item (emitted after the network layer decodes
/// `ITEM_RELEASE`).
#[derive(Event, Clone, Debug)]
pub struct ReleaseItemUseRequest {
    /// 发起使用的玩家。
    ///
    /// The acting player.
    pub entity: EntityId,
    /// 快捷栏槽位。
    ///
    /// Hotbar slot.
    pub slot: u8,
    /// 手持物品运行时 id。
    ///
    /// Item runtime id.
    pub item_runtime_id: u16,
}

/// 客户端宣告咽下一口（`EntityEvent(FEED)`）。
///
/// The client declares one swallowed bite (`EntityEvent(FEED)`).
#[derive(Event, Clone, Debug)]
pub struct ItemBiteEvent {
    /// 进食的玩家。
    ///
    /// The eating player.
    pub entity: EntityId,
    /// FEED 载荷里的物品数值 id（高 16 位）。
    ///
    /// Numeric item id carried by FEED (high 16 bits).
    pub item_runtime_id: u16,
}

/// 一种"持续使用"物品的语义画像：由版本包组件编译而来，游戏层不碰原始组件结构。
///
/// The semantic profile of one sustained-use item, compiled from version-pack
/// components so the game layer never touches raw component shapes.
///
/// 新增使用类型（盾牌、弓、药水）时只扩展这里，其余路径保持不变。
#[derive(Clone, Debug, PartialEq)]
struct UseProfile {
    /// 需要的持续时长（tick）。
    ///
    /// Required duration in ticks.
    duration_ticks: u32,
    /// 恢复的饥饿点数。
    ///
    /// Hunger points restored.
    nutrition: i32,
    /// 饱和度倍率（实际增量 = nutrition * ratio * 2）。
    ///
    /// Saturation multiplier (actual gain is nutrition * ratio * 2).
    saturation_ratio: f32,
    /// 满饥饿时是否仍可食用。
    ///
    /// Whether it stays edible at full hunger.
    can_always_eat: bool,
    /// 吃完返还的物品名（原版短名或全名）。
    ///
    /// Item returned when the stack is emptied (short or full name).
    converts_to: Option<String>,
}

impl UseProfile {
    /// 由组件表解析该物品的使用画像；不是可持续使用的物品时返回 `None`。
    ///
    /// Resolve the use profile from the component table; `None` for items with no
    /// sustained-use component.
    fn resolve(world: &World, runtime_id: u16) -> Option<Self> {
        let table = world.get_resource::<ItemComponentTable>()?;
        let food = table.get::<Food>(runtime_id)?;
        Some(Self {
            duration_ticks: table
                .use_duration_ticks(runtime_id)
                .filter(|ticks| *ticks > 0)
                .unwrap_or(DEFAULT_USE_TICKS),
            nutrition: food.nutrition,
            saturation_ratio: food.saturation_modifier.ratio(),
            can_always_eat: food.can_always_eat,
            converts_to: match food.using_converts_to.as_ref() {
                Some(MinecraftItemIdent::ItemName(name)) => Some(name.clone()),
                None => None,
            },
        })
    }
}

/// 登记开始使用：只校验并挂上计时组件，不改任何玩法状态。
///
/// Register a started use: validation and timing component only, no gameplay
/// state change.
pub fn handle_start_item_use(
    world: World,
    mut reader: EventReader<StartItemUseRequest>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());
    for request in reader.read() {
        begin_item_use(&world, request, &mut publisher);
    }
}

/// 处理结束使用：任何释放都清除计时；只有宣告吃完且计时足够才结算。
///
/// Handle a finished use: every release clears the timing component; only a
/// consumed release with enough elapsed time settles.
pub fn handle_release_item_use(
    world: World,
    mut reader: EventReader<ReleaseItemUseRequest>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());
    for request in reader.read() {
        finish_item_use(&world, request, &mut publisher);
    }
}

/// 结算客户端宣告的每一口（`EntityEvent(FEED)`）。
///
/// Settle every bite the client reports (`EntityEvent(FEED)`).
pub fn handle_item_bite(
    world: World,
    mut reader: EventReader<ItemBiteEvent>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());
    for event in reader.read() {
        bite_item_use(&world, event, &mut publisher);
    }
}

/// 咽下一口：结算一次，然后重开计时（按住不放=继续吃）。
///
/// Swallow one bite: settle it, then re-arm the timer (holding the button keeps
/// eating).
///
/// 计时未到就来的 FEED 视为伪造/乱序：丢弃并回推权威手持物品，但**不**取消这次
/// 使用（合法客户端只是发包偏早）。
///
/// A FEED that arrives before the timer elapsed is treated as forged or
/// out-of-order: dropped with an authoritative held-item pushback, but the use is
/// **not** cancelled (a legitimate client may simply be a hair early).
fn bite_item_use(world: &World, event: &ItemBiteEvent, publisher: &mut IntentPublisher<'_>) {
    let Some(state) = world.get_component::<UsingItemState>(&event.entity) else {
        return;
    };
    let state = state.clone();
    if state.item_runtime_id != event.item_runtime_id {
        log::debug!(
            "[item-use] feed ignored: reports item {} while using {}",
            event.item_runtime_id,
            state.item_runtime_id
        );
        return;
    }
    // 参照 PowerNukkitX `ActorEventHandler`：基岩版客户端在进食过程中持续上报
    // `EntityEvent(FEED)`，服务端需校验后回传给本人并广播给同世界观察者，
    // 客户端收到回传后才会播放咀嚼音效（`random.eat`）与食物碎屑粒子。
    publish_feed_broadcast(world, &event.entity, state.item_runtime_id, publisher);
    if !state.elapsed_enough() {
        log::debug!(
            "[item-use] chewing feed: elapsed {}ms < required {}ms",
            state.started_at.elapsed().as_millis(),
            state.required.as_millis()
        );
        return;
    }
    if !settle_use(world, &event.entity, &state, publisher) {
        end_item_use(world, &event.entity, publisher);
        publish_hunger_sync(world, &event.entity, publisher);
        return;
    }
    rearm_item_use(world, &event.entity, &state, publisher);
}

/// 结算成功后重开计时；槽位不再是可吃物品或已经吃不下时结束这次使用。
///
/// Re-arm after a successful settle; end the use once the slot no longer holds
/// edible food.
fn rearm_item_use(
    world: &World,
    entity: &EntityId,
    state: &UsingItemState,
    publisher: &mut IntentPublisher<'_>,
) {
    let next_edible = world
        .get_component::<PlayerInventory>(entity)
        .and_then(|inventory| held_stack(&inventory, state.slot))
        .and_then(|stack| UseProfile::resolve(world, stack.runtime_id))
        .filter(|profile| crate::hunger::can_eat(world, entity, profile.can_always_eat));
    let Some(profile) = next_edible else {
        end_item_use(world, entity, publisher);
        return;
    };
    world.remove_component::<UsingItemState>(entity);
    world.add_component(
        entity,
        UsingItemState {
            started_at: Instant::now(),
            // 一口至少一个时长：重开后洪泛的 FEED 也吃不快。
            required: TICK.saturating_mul(profile.duration_ticks),
            ..state.clone()
        },
    );
}

/// 校验并挂上 [`UsingItemState`]；返回 `true` 表示计时已开始。
///
/// Validate and attach [`UsingItemState`]; `true` means timing started.
///
/// 拒绝时把权威手持物品回推一次：客户端会先本地预测"吃掉一个"，不回推就会
/// 停在错误的数量上（也是"饱食度满了却还在吃"的观感来源）。
///
/// On refusal the authoritative held item is pushed back once: the client predicts
/// the bite locally, so without the correction it stays on a wrong count — which is
/// also what "still eating at a full food bar" looks like.
fn begin_item_use(
    world: &World,
    request: &StartItemUseRequest,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    // 结构性不一致（乱序包、别的物品的点击、非使用类物品）静默忽略：客户端对
    // 这些情形没有任何本地预测，回推只是噪声。只有真正的"这口吃不下去"才回推。
    //
    // Structural mismatches (out-of-order packets, a click with another item, an
    // item that is not a sustained use at all) are ignored silently: the client
    // predicted nothing there, so a pushback is pure noise. Only a real "this bite
    // is not allowed" needs the correction.
    if request.slot > 8 {
        log::debug!("[item-use] start ignored: slot {} is not a hotbar slot", request.slot);
        return false;
    }
    let Some(inventory) = world.get_component::<PlayerInventory>(&request.entity) else {
        return false;
    };
    // 手持槽位必须是权威选中槽：切槽动画与乱序包一律忽略。
    if inventory.selected_slot() != request.slot {
        log::debug!(
            "[item-use] start ignored: claimed slot {} while holding {}",
            request.slot,
            inventory.selected_slot()
        );
        return false;
    }
    let Some(stack) = held_stack(&inventory, request.slot) else {
        return false;
    };
    if stack.runtime_id != request.item_runtime_id {
        log::debug!(
            "[item-use] start ignored: claimed item {} while holding {}",
            request.item_runtime_id,
            stack.runtime_id
        );
        return false;
    }
    let is_empty_bucket = world.get_resource::<ItemComponentTable>().is_some_and(|table| {
        table.has::<sc_packloader::item::Bucket>(stack.runtime_id)
            && !table.has::<sc_packloader::item::UsePlaceBlock>(stack.runtime_id)
    });
    if is_empty_bucket {
        if let (Some(mut queue), Some(mut reservations)) = (
            world.get_resource_mut::<sc_block::write::BlockChangeQueue>(),
            world.get_resource_mut::<crate::block::interaction::BlockPlacementReservations>(),
        ) {
            if crate::block::interaction::bucket::try_scoop_in_air(
                world,
                request.entity,
                request.slot,
                stack.runtime_id,
                &mut queue,
                &mut reservations,
                publisher,
            ) {
                return false;
            }
        }
    }
    let Some(profile) = UseProfile::resolve(world, stack.runtime_id) else {
        return false;
    };
    if !crate::hunger::eats_here(world, &request.entity) {
        log::debug!("[item-use] start refused: gamemode does not eat");
        return false;
    }
    // 参照 PowerNukkitX `Item::foodOnClickAir`：满饱食度且非 `can_always_eat` 食物时
    // 拒绝进入使用状态，主动下发 `USING_ITEM=false` + `SyncHunger` + `SyncHeldItem`
    // 终止客户端本地预测的进食动画。
    if !crate::hunger::can_eat(world, &request.entity, profile.can_always_eat) {
        log::debug!("[item-use] start refused: food bar is full");
        world.remove_component::<UsingItemState>(&request.entity);
        publish_using_item_flag(world, &request.entity, publisher);
        publish_hunger_sync(world, &request.entity, publisher);
        push_held_item(world, &request.entity, request.slot, publisher);
        return false;
    }
    log::debug!(
        "[item-use] start: item={} slot={} ticks={}",
        stack.runtime_id,
        request.slot,
        profile.duration_ticks
    );
    // 再次右键 = 重新开始计时（原版松开再按会重置咀嚼）。
    world.remove_component::<UsingItemState>(&request.entity);
    world.add_component(
        &request.entity,
        UsingItemState {
            slot: request.slot,
            item_runtime_id: stack.runtime_id,
            started_at: Instant::now(),
            required: TICK.saturating_mul(profile.duration_ticks),
        },
    );
    publish_using_item_flag(world, &request.entity, publisher);
    true
}

/// 结束一次使用：清除计时并回推权威手持物品；**不**结算。
///
/// End one use: clear the timing and push the authoritative held item back;
/// **never** settle.
///
/// `ITEM_RELEASE` 只表示"停止使用"，吃完由 FEED 负责。若在这里按计时兜底结算，
/// 按住超过一个时长却没发 FEED 的客户端就会白多吃一口。回推手持物品用于收敛客户端
/// 的本地预测（它会自行扣数）。
///
/// `ITEM_RELEASE` only means "stopped using"; FEED owns completion. Settling here as
/// a timer fallback would hand a free bite to any client that held the button past one
/// duration without reporting FEED. Pushing the held item back still converges the
/// client's own predicted decrement.
fn finish_item_use(
    world: &World,
    request: &ReleaseItemUseRequest,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(state) = world.get_component::<UsingItemState>(&request.entity) else {
        return;
    };
    let state = state.clone();
    world.remove_component::<UsingItemState>(&request.entity);
    publish_using_item_flag(world, &request.entity, publisher);
    if state.slot != request.slot || state.item_runtime_id != request.item_runtime_id {
        log::debug!(
            "[item-use] release does not match the running use (use slot={} item={}, release slot={} item={})",
            state.slot,
            state.item_runtime_id,
            request.slot,
            request.item_runtime_id
        );
        return;
    }
    // 参照 PowerNukkitX `InventoryTransactionHandler` (ITEM_RELEASE):
    // 若已用满进食时长，松手释放时也完成一次结算，防止客户端未再发最后一条 FEED 导致吞口。
    if state.elapsed_enough() {
        let _ = settle_use(world, &request.entity, &state, publisher);
        return;
    }
    log::debug!(
        "[item-use] release stops the use early: elapsed {}ms of {}ms",
        state.started_at.elapsed().as_millis(),
        state.required.as_millis()
    );
    push_held_item(world, &request.entity, state.slot, publisher);
}

/// 结算一次吃完的使用：恢复饥饿、消耗物品、返还容器、同步与表现。
///
/// Settle one finished meal: restore hunger, consume the item, return the
/// container, then sync and present.
fn settle_use(
    world: &World,
    entity: &EntityId,
    state: &UsingItemState,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    let Some(profile) = UseProfile::resolve(world, state.item_runtime_id) else {
        return refused(world, entity, state.slot, "settle", "component definition disappeared", publisher);
    };
    // 计时期间被改成创造/旁观：不结算，避免凭空吞掉物品。
    if !crate::hunger::eats_here(world, entity) {
        return refused(world, entity, state.slot, "settle", "gamemode changed mid-meal", publisher);
    }
    let Some(inventory) = world.get_component::<PlayerInventory>(entity) else {
        return refused(world, entity, state.slot, "settle", "player has no inventory", publisher);
    };
    let Some(stack) = held_stack(&inventory, state.slot) else {
        return refused(world, entity, state.slot, "settle", "held slot became empty", publisher);
    };
    // 计时期间物品可能已被吃掉或换走：一切以权威库存为准。
    if stack.runtime_id != state.item_runtime_id {
        return refused(world, entity, state.slot, "settle", "held item changed mid-meal", publisher);
    }
    if !crate::hunger::can_eat(world, entity, profile.can_always_eat) {
        return refused(world, entity, state.slot, "settle", "food bar is full", publisher);
    }
    let fed = crate::hunger::feed_player(world, entity, profile.nutrition, profile.saturation_ratio);
    let next = remaining_stack(world, &inventory, &stack, &profile);
    inventory.set(state.slot as usize, next.clone());
    sync_slot(world, entity, state.slot, &next, publisher);
    if fed {
        publish_hunger_sync(world, entity, publisher);
    }
    // 参照 PowerNukkitX `Item::foodOnUse` -> `player.completeUsingItem(runtimeId, EAT)`：
    // 下发 `CompletedUsingItem` 结束客户端本轮进食循环。
    if let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) {
        publisher.publish(CompleteItemUse {
            entity_id: actor.0,
            item_runtime_id: state.item_runtime_id,
            method: ItemUseMethodCue::Eat,
        });
    }
    // 与原版及 PowerNukkitX `Item::foodOnUse` 一致：每吃完一件食物播放一次打嗝音效（`random.burp`）。
    publish_sound(world, entity, SoundCue::Burp, publisher);
    log::debug!(
        "[item-use] settled: item={} slot={} nutrition={} held={}",
        state.item_runtime_id,
        state.slot,
        profile.nutrition,
        next.count
    );
    true
}

/// 吃掉一口后的槽位结果：多则减一，空则换成返还容器（若声明）。
///
/// Slot result after one bite: decrement a stack, or replace an emptied slot with
/// the declared container.
fn remaining_stack(
    world: &World,
    inventory: &PlayerInventory,
    stack: &ItemStack,
    profile: &UseProfile,
) -> ItemStack {
    let converted = profile
        .converts_to
        .as_deref()
        .and_then(|name| resolve_runtime_id(world, name));
    if stack.count > 1 {
        let mut remainder = stack.clone();
        remainder.count -= 1;
        // 堆里还有剩：返还物另放入背包（蜂蜜瓶堆叠时逐个变成玻璃瓶）。
        if let (Some(runtime_id), Some(registry)) = (converted, world.get_resource::<ItemRegistry>())
        {
            let leftover = inventory.insert(ItemStack::new(runtime_id, 1), &registry);
            if leftover > 0 {
                log::debug!("[item-use] 背包已满，{leftover} 个返还物品无处安放");
            }
        }
        return remainder;
    }
    match converted {
        Some(runtime_id) => ItemStack::new(runtime_id, 1),
        None => ItemStack::EMPTY,
    }
}

/// 读取槽位内非空物品堆。
///
/// Read a non-empty stack from one slot.
fn held_stack(inventory: &PlayerInventory, slot: u8) -> Option<ItemStack> {
    let stack = inventory.get(slot as usize)?;
    (!stack.is_empty()).then_some(stack)
}

/// 把版本包短名（`bowl`）或全名（`minecraft:bowl`）解析为网络运行时 id。
///
/// Resolve a pack short name (`bowl`) or full name (`minecraft:bowl`) into a
/// network runtime id.
fn resolve_runtime_id(world: &World, name: &str) -> Option<u16> {
    world.get_resource::<ItemRegistry>()?.runtime_id_by_name(&qualified(name))
}

/// 无命名空间的物品名补 `minecraft:` 前缀。
///
/// Prefix a namespace-less item name with `minecraft:`.
fn qualified(name: &str) -> Cow<'_, str> {
    match name {
        _ if name.contains(':') => Cow::Borrowed(name),
        other => Cow::Owned(format!("minecraft:{other}")),
    }
}

/// 记录一次拒绝并回推权威手持物品；恒返回 `false` 便于在守卫里直接 `return`。
///
/// Log one refusal and push the authoritative held item back; always returns
/// `false` so guards can `return` it directly.
#[allow(clippy::too_many_arguments)]
fn refused(
    world: &World,
    entity: &EntityId,
    slot: u8,
    phase: &str,
    reason: &str,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    let item = world
        .get_component::<PlayerInventory>(entity)
        .and_then(|inventory| inventory.get(slot as usize))
        .map(|stack| stack.runtime_id);
    log::debug!(
        "[item-use] {phase} refused: {reason} (entity slot={slot} held item={item:?})"
    );
    push_held_item(world, entity, slot, publisher);
    false
}

/// 回推权威手持物品：客户端会本地预测咀嚼与扣数，被拒绝时必须把它拉回真值。
///
/// Push the authoritative held item back: the client predicts chewing and the
/// decrement locally, so a refusal must snap it back to the real value.
fn push_held_item(
    world: &World,
    entity: &EntityId,
    slot: u8,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) else {
        return;
    };
    let Some(stack) = world
        .get_component::<PlayerInventory>(entity)
        .and_then(|inventory| inventory.get(slot as usize))
    else {
        return;
    };
    publisher.publish(SyncHeldItem {
        entity_id: actor.0,
        slot,
        stack,
    });
}

/// 同步变化槽位：背包容器与手持副本两份都要发。
///
/// Sync the changed slot: both the inventory container and the held copy.
fn sync_slot(
    world: &World,
    entity: &EntityId,
    slot: u8,
    stack: &ItemStack,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) else {
        return;
    };
    publisher.publish(UpdateInventorySlot {
        entity_id: actor.0,
        slot,
        stack: stack.clone(),
    });
    publisher.publish(SyncHeldItem {
        entity_id: actor.0,
        slot,
        stack: stack.clone(),
    });
}

/// 饥饿变化同步：只下发饥饿三属性，不重发整张属性表。
///
/// Hunger sync: ships only the three hunger attributes, not the whole table.
fn publish_hunger_sync(world: &World, entity: &EntityId, publisher: &mut IntentPublisher<'_>) {
    let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) else {
        return;
    };
    publisher.publish(SyncHunger {
        entity_id: actor.0,
    });
}

/// 结束一次使用：清计时并同步 USING_ITEM=false。
///
/// End one use: drop the timing and sync USING_ITEM=false.
fn end_item_use(world: &World, entity: &EntityId, publisher: &mut IntentPublisher<'_>) {
    if world.get_component::<UsingItemState>(entity).is_some() {
        world.remove_component::<UsingItemState>(entity);
        publish_using_item_flag(world, entity, publisher);
    }
}

/// 把"正在使用物品"位同步出去：咀嚼动作与循环音由客户端自己演。
///
/// Sync the "using item" bit; the client performs the chewing action and its looped
/// sound itself.
fn publish_using_item_flag(world: &World, entity: &EntityId, publisher: &mut IntentPublisher<'_>) {
    let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) else {
        return;
    };
    publisher.publish(SyncUsingItem { entity_id: actor.0 });
}

/// 广播进食咀嚼 `EntityEvent(FEED)` 给本人与同世界观察者（驱动咀嚼音效与食物碎屑粒子）。
fn publish_feed_broadcast(
    world: &World,
    entity: &EntityId,
    item_runtime_id: u16,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(entity) else {
        return;
    };
    let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(entity) else {
        return;
    };
    publisher.publish(BroadcastEntityFeed {
        world_id: (*world_id).clone(),
        entity_id: actor.0,
        data: (item_runtime_id as i32) << 16,
    });
}

/// 在玩家脚下发一条语义音效。
///
/// Emit one semantic sound cue at the player's feet.
fn publish_sound(
    world: &World,
    entity: &EntityId,
    cue: SoundCue,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(entity) else {
        return;
    };
    let position = world
        .get_component::<sc_entity::motion::Transform>(entity)
        .map(|transform| {
            let position = transform.inner.read().position;
            (position.x, position.y, position.z)
        })
        .unwrap_or((0.0, 0.0, 0.0));
    publisher.publish(PlaySound {
        world_id: world_id.as_ref().clone(),
        cue,
        data: 0,
        x: position.0,
        y: position.1,
        z: position.2,
    });
}

/// 外部中断（切槽、死亡、打开容器等）统一清除使用计时。
///
/// External interruption (slot switch, death, opening a container, ...) clears the
/// use timing through this entry point.
pub fn cancel_item_use(world: &World, entity: &EntityId) {
    world.remove_component::<UsingItemState>(entity);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetworkIntent;
    use sc_entity::MinecraftEntityId;
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_packloader::item::ItemComponents;
    use sc_item::{ItemDefinition, PlayerInventory};
    use sc_utils::game::client::MinecraftClient;
    use sc_utils::world::client_data::MinecraftClientData;
    use sc_utils::game::gamemode::Gamemode;
    use serde_json::json;
    use std::time::Duration;

    const APPLE: u16 = 10;
    const STEW: u16 = 11;
    const BOWL: u16 = 12;
    const HONEY: u16 = 13;
    const BOTTLE: u16 = 14;
    const STONE: u16 = 99;

    fn attribute(value: f32, max: f32) -> EntityAttribute {
        EntityAttribute {
            min_value: 0.0,
            max_value: max,
            default_min_value: 0.0,
            default_max_value: max,
            default_value: value,
            current_value: value,
            should_send: true,
        }
    }

    /// 与版本包 `items/*.json` 的 `components` 同形，直接喂给组件表。
    fn components(value: serde_json::Value) -> ItemComponents {
        serde_json::from_value(value).expect("components parse")
    }

    /// 玩家 + 饥饿属性 + 组件表 + 物品注册表；`gamemode` 由调用方指定。
    fn world_with(gamemode: Gamemode, hunger: f32, saturation: f32) -> (World, EntityId) {
        let world = World::new();
        let entity = world.spawn(sc_utils::components::DisplayName("eater".to_string()));
        let mut attributes = std::collections::HashMap::new();
        attributes.insert(EntityAttributes::MAX_HEALTH.to_string(), attribute(20.0, 20.0));
        attributes.insert(EntityAttributes::MAX_HUNGER.to_string(), attribute(hunger, 20.0));
        attributes.insert(EntityAttributes::SATURATION.to_string(), attribute(saturation, 20.0));
        attributes.insert(EntityAttributes::EXHAUSTION.to_string(), attribute(0.0, 40.0));
        world.add_component(&entity, EntityAttributes::from_map(attributes));
        world.add_component(&entity, PlayerInventory::new(36));
        world.add_component(&entity, MinecraftEntityId(7));
        // 表现层需要世界与坐标（音效走 PlaySound 意图，不需要真的世界存储）。
        world.add_component(&entity, sc_world::manager::MinecraftWorldId::random());
        world.add_component(
            &entity,
            sc_entity::motion::Transform::new(
                sc_entity::motion::Position::new(0.0, 64.0, 0.0),
                sc_entity::motion::Rotation::default(),
            ),
        );
        let mut data = MinecraftClientData::default();
        data.gamemode = gamemode;
        world.add_component(&entity, MinecraftClient::new(entity, world.clone(), data));

        let registry = ItemRegistry::new();
        registry.upsert(ItemDefinition::new(APPLE, "minecraft:apple"));
        registry.upsert(ItemDefinition::new(STEW, "minecraft:mushroom_stew").max_stack_size(1));
        registry.upsert(ItemDefinition::new(BOWL, "minecraft:bowl"));
        registry.upsert(ItemDefinition::new(HONEY, "minecraft:honey_bottle"));
        registry.upsert(ItemDefinition::new(BOTTLE, "minecraft:glass_bottle"));
        registry.upsert(ItemDefinition::new(STONE, "minecraft:stone"));
        world.insert_resource(registry);

        let mut table = ItemComponentTable::new();
        table.insert(
            APPLE,
            components(json!({
                "minecraft:food": { "nutrition": 4, "saturation_modifier": "low" },
                "minecraft:use_duration": 32
            })),
        );
        table.insert(
            STEW,
            components(json!({
                "minecraft:food": {
                    "nutrition": 6,
                    "saturation_modifier": "normal",
                    "using_converts_to": "bowl"
                },
                "minecraft:use_duration": 32
            })),
        );
        table.insert(
            HONEY,
            components(json!({
                "minecraft:food": {
                    "nutrition": 6,
                    "saturation_modifier": "poor",
                    "can_always_eat": true,
                    "using_converts_to": "glass_bottle"
                },
                "minecraft:use_duration": 40
            })),
        );
        world.insert_resource(table);
        (world, entity)
    }

    fn inventory_of(world: &World, entity: &EntityId) -> std::sync::Arc<PlayerInventory> {
        world.get_component::<PlayerInventory>(entity).expect("inventory")
    }

    fn hunger_of(world: &World, entity: &EntityId) -> f32 {
        world
            .get_component::<EntityAttributes>(entity)
            .and_then(|attributes| attributes.get(EntityAttributes::MAX_HUNGER))
            .map(|attribute| attribute.current_value)
            .unwrap_or(f32::NAN)
    }

    fn saturation_of(world: &World, entity: &EntityId) -> f32 {
        world
            .get_component::<EntityAttributes>(entity)
            .and_then(|attributes| attributes.get(EntityAttributes::SATURATION))
            .map(|attribute| attribute.current_value)
            .unwrap_or(f32::NAN)
    }

    /// 客户端的"开始使用"包；拒绝时服务端会回推手持物品（本辅助丢弃这些意图）。
    fn start(world: &World, entity: &EntityId, slot: u8, item: u16) -> bool {
        let mut outbox = NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        begin_item_use(
            world,
            &StartItemUseRequest { entity: *entity, slot, item_runtime_id: item },
            &mut publisher,
        )
    }

    /// 把整条时间线推到过去（开始计时与上次音效一起），模拟"已经咬了一会儿"。
    fn age(world: &World, entity: &EntityId, elapsed: Duration) {
        let state: UsingItemState = (*world
            .get_component::<UsingItemState>(entity)
            .expect("using state"))
        .clone();
        world.remove_component::<UsingItemState>(entity);
        world.add_component(
            entity,
            UsingItemState {
                started_at: state.started_at - elapsed,
                ..state
            },
        );
    }

    /// 客户端的"停止使用"包：只带槽位与物品，永不结算。
    fn release(world: &World, entity: &EntityId, slot: u8, item: u16) -> Vec<NetworkIntent> {
        let mut outbox = NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        finish_item_use(
            world,
            &ReleaseItemUseRequest { entity: *entity, slot, item_runtime_id: item },
            &mut publisher,
        );
        outbox.drain()
    }

    /// 咽下一口的包（`EntityEvent(FEED)`）：唯一的结算入口。
    fn bite(world: &World, entity: &EntityId, item: u16) -> Vec<NetworkIntent> {
        let mut outbox = NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        bite_item_use(
            world,
            &ItemBiteEvent { entity: *entity, item_runtime_id: item },
            &mut publisher,
        );
        outbox.drain()
    }

    fn count(intents: &[NetworkIntent], is: impl Fn(&NetworkIntent) -> bool) -> usize {
        intents.iter().filter(|intent| is(intent)).count()
    }

    /// FEED 才是"咽下一口"的权威信号：结算一口并重开计时。
    ///
    /// FEED is the authoritative "one bite swallowed" signal: settle one bite and
    /// re-arm the timer.
    #[test]
    fn feed_settles_a_bite_and_rearms_the_timer() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 3));
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(1_700));
        let bites = |world: &World| {
            let mut outbox = NetworkOutbox::default();
            let mut publisher = IntentPublisher::new(&mut outbox);
            bite_item_use(
                world,
                &ItemBiteEvent { entity, item_runtime_id: APPLE },
                &mut publisher,
            );
            outbox.drain()
        };
        let intents = bites(&world);
        assert_eq!(hunger_of(&world, &entity), 14.0, "one bite restores 4");
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(2));
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::UpdateInventorySlot(_))),
            1
        );
        // 重开计时：连发的 FEED 不能把整堆瞬间吃光。
        let before = hunger_of(&world, &entity);
        let flood = bites(&world);
        assert_eq!(hunger_of(&world, &entity), before, "second bite needs its own timer");
        assert_eq!(
            count(&flood, |i| matches!(i, NetworkIntent::UpdateInventorySlot(_))),
            0,
            "an early FEED consumes nothing: {flood:?}"
        );
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(2));
        age(&world, &entity, Duration::from_millis(1_700));
        bites(&world);
        assert_eq!(hunger_of(&world, &entity), 18.0, "timer re-armed, next bite lands");
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1));
    }

    /// 没有使用中的计时就没有可结算的东西：FEED 必须完全无副作用。
    ///
    /// No running timer means nothing to settle: a stray FEED must be side-effect
    /// free.
    #[test]
    fn feed_without_a_running_use_does_nothing() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        inventory_of(&world, &entity).set(0, ItemStack::new(APPLE, 1));
        let intents = {
            let mut outbox = NetworkOutbox::default();
            let mut publisher = IntentPublisher::new(&mut outbox);
            bite_item_use(
                &world,
                &ItemBiteEvent { entity, item_runtime_id: APPLE },
                &mut publisher,
            );
            outbox.drain()
        };
        assert!(intents.is_empty(), "a stray FEED is silent: {intents:?}");
        assert_eq!(hunger_of(&world, &entity), 10.0);
    }

    /// FEED 报的物品与使用中的物品不符时不结算（防止拿 A 吃 B）。
    ///
    /// A FEED naming another item than the one in use must not settle anything.
    #[test]
    fn feed_for_another_item_is_ignored() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(1_700));
        let intents = {
            let mut outbox = NetworkOutbox::default();
            let mut publisher = IntentPublisher::new(&mut outbox);
            bite_item_use(
                &world,
                &ItemBiteEvent { entity, item_runtime_id: STEW },
                &mut publisher,
            );
            outbox.drain()
        };
        assert!(intents.is_empty(), "mismatched FEED is inert: {intents:?}");
        assert_eq!(hunger_of(&world, &entity), 10.0);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1));
        assert!(
            world.get_component::<UsingItemState>(&entity).is_some(),
            "the real meal keeps running"
        );
    }

    /// 吃完最后一口后计时结束：槽位变成返还容器就不再继续吃。
    ///
    /// After the last bite the use ends: a returned container is not food.
    #[test]
    fn last_bite_ends_the_use() {
        let (world, entity) = world_with(Gamemode::Survival, 5.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(STEW, 1));
        assert!(start(&world, &entity, 0, STEW));
        age(&world, &entity, Duration::from_millis(1_700));
        let mut outbox = NetworkOutbox::default();
        {
            let mut publisher = IntentPublisher::new(&mut outbox);
            bite_item_use(
                &world,
                &ItemBiteEvent { entity, item_runtime_id: STEW },
                &mut publisher,
            );
        }
        assert_eq!(inventory.get(0).map(|stack| stack.runtime_id), Some(BOWL));
        assert!(
            world.get_component::<UsingItemState>(&entity).is_none(),
            "a bowl is not food, so the use ends"
        );
    }

    #[test]
    fn meal_restores_hunger_saturation_and_consumes_one_item() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 3));
        assert!(start(&world, &entity, 0, APPLE));
        assert_eq!(
            world.get_component::<UsingItemState>(&entity).map(|state| state.required),
            Some(Duration::from_millis(32 * 50)),
            "duration comes from minecraft:use_duration"
        );
        age(&world, &entity, Duration::from_millis(1_700));
        let intents = bite(&world, &entity, APPLE);
        assert_eq!(hunger_of(&world, &entity), 14.0, "apple restores 4");
        // nutrition * ratio * 2 = 4 * 0.3 * 2
        assert!((saturation_of(&world, &entity) - 2.4).abs() < 1e-5);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(2));
        assert_eq!(count(&intents, |i| matches!(i, NetworkIntent::UpdateInventorySlot(_))), 1);
        assert_eq!(count(&intents, |i| matches!(i, NetworkIntent::SyncHeldItem(_))), 1);
        assert_eq!(count(&intents, |i| matches!(i, NetworkIntent::SyncHunger(_))), 1);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::PlaySound(_))),
            1,
            "chewing only: the bar was not full, so no burp"
        );
    }

    #[test]
    fn partial_stack_bites_put_the_container_in_the_backpack() {
        let (world, entity) = world_with(Gamemode::Survival, 5.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(HONEY, 3));
        assert!(start(&world, &entity, 0, HONEY));
        age(&world, &entity, Duration::from_millis(2_100));
        bite(&world, &entity, HONEY);
        let stack = inventory.get(0).expect("slot 0");
        assert_eq!(stack.runtime_id, HONEY);
        assert_eq!(stack.count, 2, "honey stack decrements by one");
        assert_eq!(
            inventory.get(1).map(|bottle| bottle.runtime_id),
            Some(BOTTLE),
            "the returned bottle goes to the next free slot"
        );
    }

    #[test]
    /// 提前松手（计时不足）：不结算，但必须把权威手持物品回推给客户端。
    fn releasing_early_cancels_and_corrects_the_client() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        assert!(start(&world, &entity, 0, APPLE));
        let intents = release(&world, &entity, 0, APPLE);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncHeldItem(_))),
            1,
            "stopping pushes the authoritative held item back: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::UpdateInventorySlot(_))),
            0,
            "nothing changed in the container, so no slot fact: {intents:?}"
        );
        assert_eq!(hunger_of(&world, &entity), 10.0);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1));
        assert!(world.get_component::<UsingItemState>(&entity).is_none());
    }

    /// 连贯性由 `USING_ITEM` 位承担：一次会话只在开/关各下发一次，
    /// 中途的每口既不重推标志、也不再制造 `random.eat`。
    ///
    /// Continuity belongs to the `USING_ITEM` bit: one session pushes it once on and
    /// once off, and the bites in between re-push nothing and manufacture no
    /// `random.eat`.
    #[test]
    fn using_item_flag_toggles_once_per_session() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        inventory_of(&world, &entity).set(0, ItemStack::new(APPLE, 4));
        let started = {
            let mut outbox = NetworkOutbox::default();
            let mut publisher = IntentPublisher::new(&mut outbox);
            let started = begin_item_use(
                &world,
                &StartItemUseRequest { entity, slot: 0, item_runtime_id: APPLE },
                &mut publisher,
            );
            (started, outbox.drain())
        };
        assert!(started.0);
        assert_eq!(
            count(&started.1, |i| matches!(i, NetworkIntent::SyncUsingItem(_))),
            1,
            "starting raises the flag: {started:?}"
        );
        age(&world, &entity, Duration::from_millis(1_700));
        let first = bite(&world, &entity, APPLE);
        age(&world, &entity, Duration::from_millis(1_700));
        let second = bite(&world, &entity, APPLE);
        assert_eq!(
            count(&first, |i| matches!(i, NetworkIntent::SyncUsingItem(_)))
                + count(&second, |i| matches!(i, NetworkIntent::SyncUsingItem(_))),
            0,
            "a continuing use re-pushes nothing: {first:?} {second:?}"
        );
        assert_eq!(
            count(&second, |i| matches!(i, NetworkIntent::PlaySound(_))),
            1,
            "each swallowed item burps once: {second:?}"
        );
        let stopped = release(&world, &entity, 0, APPLE);
        assert_eq!(
            count(&stopped, |i| matches!(i, NetworkIntent::SyncUsingItem(_))),
            1,
            "stopping lowers the flag: {stopped:?}"
        );
    }

    /// `ITEM_RELEASE` 达到食用时长时结算一次（参照 PowerNukkitX
    /// `InventoryTransactionHandler`）；未达到时长时仅取消使用、不消费物品。
    #[test]
    fn release_settles_only_after_duration_elapsed() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 2));
        assert!(start(&world, &entity, 0, APPLE));
        // 未到时长松手：只取消，不结算。
        age(&world, &entity, Duration::from_millis(500));
        release(&world, &entity, 0, APPLE);
        assert_eq!(hunger_of(&world, &entity), 10.0, "early release does not settle");
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(2));
        assert!(world.get_component::<UsingItemState>(&entity).is_none());

        // 达到时长松手：结算一口并结束使用。
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(1_700));
        let intents = release(&world, &entity, 0, APPLE);
        assert_eq!(hunger_of(&world, &entity), 14.0, "elapsed release settles once");
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1));
        assert!(world.get_component::<UsingItemState>(&entity).is_none());
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::PlaySound(_))),
            1,
            "completed release burps once: {intents:?}"
        );
    }

    #[test]
    fn full_hunger_rejects_plain_food_but_not_always_edible() {
        let (world, entity) = world_with(Gamemode::Survival, 20.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        // 参照 PowerNukkitX `Item::foodOnClickAir`：满饥饿时普通食物不能起手进食，
        // 立刻回推 SyncHunger + SyncHeldItem，不置位 USING_ITEM。
        let mut outbox = NetworkOutbox::default();
        let started = {
            let mut publisher = IntentPublisher::new(&mut outbox);
            begin_item_use(
                &world,
                &StartItemUseRequest { entity, slot: 0, item_runtime_id: APPLE },
                &mut publisher,
            )
        };
        assert!(!started, "full hunger must refuse plain food at start");
        assert!(world.get_component::<UsingItemState>(&entity).is_none());
        let plain = outbox.drain();
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1), "nothing eaten");
        assert_eq!(hunger_of(&world, &entity), 20.0);
        assert_eq!(
            count(&plain, |i| matches!(i, NetworkIntent::SyncHunger(_))),
            1,
            "refused start syncs hunger: {plain:?}"
        );
        assert_eq!(
            count(&plain, |i| matches!(i, NetworkIntent::SyncHeldItem(_))),
            1,
            "refused start corrects held item: {plain:?}"
        );
        assert_eq!(
            count(&plain, |i| matches!(i, NetworkIntent::SyncUsingItem(_))),
            1,
            "refused start actively clears USING_ITEM=false: {plain:?}"
        );

        inventory.set(0, ItemStack::new(HONEY, 1));
        assert!(start(&world, &entity, 0, HONEY), "can_always_eat still starts");
        age(&world, &entity, Duration::from_millis(2_100));
        let intents = bite(&world, &entity, HONEY);
        assert_eq!(inventory.get(0).map(|stack| stack.runtime_id), Some(BOTTLE));
        // 饥饿已满仍会补饱和度（原版：吃饱后再吃金胡萝卜/蜂蜜依然有效），
        // 因此饥饿同步照发，但饥饿值不变。
        assert_eq!(hunger_of(&world, &entity), 20.0, "hunger stays capped");
        // 6 * 0.1 * 2 = 1.2
        assert!((saturation_of(&world, &entity) - 1.2).abs() < 1e-5);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncHunger(_))),
            1,
            "saturation changed, so the hunger subset syncs: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::CompleteItemUse(_))),
            1,
            "a swallowed item emits CompletedUsingItem: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::PlaySound(_))),
            1,
            "a swallowed item burps: {intents:?}"
        );
    }

    /// 咀嚼中途饱食度变满（如外部效果/指令回满）时，结算拒绝必须回推权威手持物品、
    /// 同步饥饿值并立即结束 `UsingItemState`（关闭 `USING_ITEM` 标志）。
    #[test]
    fn refusing_a_bite_pushes_the_held_item_back() {
        let (world, entity) = world_with(Gamemode::Survival, 16.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 3));
        assert!(start(&world, &entity, 0, APPLE));
        // 模拟进食中途饱食度被其他机制补满。
        world
            .get_component::<EntityAttributes>(&entity)
            .expect("attributes")
            .get_mut(EntityAttributes::MAX_HUNGER)
            .expect("hunger")
            .current_value = 20.0;
        age(&world, &entity, Duration::from_millis(1_700));
        let intents = bite(&world, &entity, APPLE);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncHeldItem(_))),
            1,
            "one correction push: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncHunger(_))),
            1,
            "refused bite syncs hunger: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncUsingItem(_))),
            1,
            "refused bite lowers USING_ITEM: {intents:?}"
        );
        assert!(world.get_component::<UsingItemState>(&entity).is_none());
        let held = intents
            .iter()
            .find_map(|i| match i {
                NetworkIntent::SyncHeldItem(h) => Some(h),
                _ => None,
            })
            .expect("SyncHeldItem present");
        assert_eq!(held.stack.count, 3, "the correction carries the real count");
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(3));
    }

    /// 咀嚼中途的 `FEED` 必须广播 `BroadcastEntityFeed`（触发客户端咀嚼音效与食物碎屑粒子），
    /// 且不提前消费物品、不打断进食状态。
    #[test]
    fn mid_chew_feed_broadcasts_entity_feed_without_consuming() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 2));
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(400));
        let intents = bite(&world, &entity, APPLE);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::BroadcastEntityFeed(_))),
            1,
            "mid-chew FEED must echo BroadcastEntityFeed: {intents:?}"
        );
        let feed = intents
            .iter()
            .find_map(|i| match i {
                NetworkIntent::BroadcastEntityFeed(f) => Some(f),
                _ => None,
            })
            .expect("BroadcastEntityFeed present");
        assert_eq!(feed.data, (APPLE as i32) << 16);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(2));
        assert!(world.get_component::<UsingItemState>(&entity).is_some());
    }

    /// 非使用类物品（剑/方块之外的手持物右键）不该产生任何出站意图。
    ///
    /// A non-use item (a sword, or any held item that is not a sustained use) must
    /// produce no outbound intents at all.
    #[test]
    fn unrelated_right_clicks_stay_silent() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let registry = world.get_resource::<ItemRegistry>().expect("registry");
        registry.upsert(ItemDefinition::new(STONE, "minecraft:stone"));
        inventory_of(&world, &entity).set(0, ItemStack::new(STONE, 64));
        let mut outbox = NetworkOutbox::default();
        let started = {
            let mut publisher = IntentPublisher::new(&mut outbox);
            begin_item_use(
                &world,
                &StartItemUseRequest { entity, slot: 0, item_runtime_id: STONE },
                &mut publisher,
            )
        };
        assert!(!started);
        assert!(outbox.drain().is_empty(), "no prediction to correct, so no traffic");
    }

    #[test]
    fn creative_players_never_start_a_meal() {
        let (world, entity) = world_with(Gamemode::Creative, 10.0, 0.0);
        inventory_of(&world, &entity).set(0, ItemStack::new(APPLE, 1));
        assert!(!start(&world, &entity, 0, APPLE));
    }

    #[test]
    fn switching_to_creative_mid_meal_consumes_nothing() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(1_700));
        // 把模式改掉再释放：结算必须整条放弃。
        world
            .get_component::<sc_utils::game::client::MinecraftClient>(&entity)
            .expect("client")
            .data
            .write()
            .gamemode = Gamemode::Creative;
        let intents = bite(&world, &entity, APPLE);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(1));
        assert_eq!(hunger_of(&world, &entity), 10.0);
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::SyncHeldItem(_))),
            1,
            "the refused settlement still corrects the client's held copy: {intents:?}"
        );
        assert_eq!(
            count(&intents, |i| matches!(i, NetworkIntent::UpdateInventorySlot(_))),
            0,
            "the container is untouched: {intents:?}"
        );
    }

    #[test]
    fn stale_or_mismatched_slot_claims_are_ignored() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        inventory.set_selected_slot(3);
        assert!(!start(&world, &entity, 0, APPLE), "client slot must be the held slot");
        inventory.set_selected_slot(0);
        assert!(start(&world, &entity, 0, APPLE));
        // 计时期间换成了别的物品：释放按取消处理，不吃也不掉。
        inventory.set(0, ItemStack::new(STEW, 1));
        age(&world, &entity, Duration::from_millis(1_700));
        bite(&world, &entity, APPLE);
        assert_eq!(hunger_of(&world, &entity), 10.0, "the swapped-in item is not eaten");
        assert_eq!(inventory.get(0).map(|stack| stack.runtime_id), Some(STEW));
    }

    #[test]
    fn non_food_items_have_no_use_profile() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        inventory_of(&world, &entity).set(0, ItemStack::new(STONE, 1));
        assert!(!start(&world, &entity, 0, STONE), "stone is no sustained use");
    }

    #[test]
    fn slot_switch_cancels_an_in_flight_meal() {
        let (world, entity) = world_with(Gamemode::Survival, 10.0, 0.0);
        let inventory = inventory_of(&world, &entity);
        inventory.set(0, ItemStack::new(APPLE, 1));
        assert!(start(&world, &entity, 0, APPLE));
        age(&world, &entity, Duration::from_millis(1_700));
        cancel_item_use(&world, &entity);
        bite(&world, &entity, APPLE);
        assert_eq!(hunger_of(&world, &entity), 10.0, "an interrupted meal never settles");
    }
}
