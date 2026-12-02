//! 命令网络处理器：
//! - `command_request`：CommandRequest 数据包 -> sc_command 中的 RawCommandInput 事件；
//! - `command_feedback`：来自 sc_command 的 CommandFeedback 事件 -> CommandOutput 数据包；
//! - `gamemode_command`：/gamemode 执行（玩家游戏模式切换）；
//! - `give_command`：/give 执行（测试用发放 + 槽位同步）；
//! - `summon_command`：/summon 执行（解析参数 + 调用游戏域生成服务）。
//!
//! 命令解析与权限门槛位于 sc_command；/gamemode 的状态变更与协议同步位于网络层，
//! 因为 sc_command 不得依赖 sc_entity/sc_network（会形成循环依赖）。
//!
//! Command network handlers:
//! - `command_request`: CommandRequest packet -> RawCommandInput event in sc_command;
//! - `command_feedback`: CommandFeedback event from sc_command -> CommandOutput packet;
//! - `gamemode_command`: /gamemode execution (player game-mode switch).
//! - `give_command`: /give execution (testing grant + slot sync).
//! - `summon_command`: /summon execution (argument parsing + the game-domain
//!   spawn service; the spawn rules themselves live in `sc_game::entity`).
//!
//! Command parsing and permission gates live in sc_command; /gamemode state changes
//! and protocol sync live in the network layer, since sc_command must not depend on
//! sc_entity/sc_network (would be a cyclic dependency).

use sc_command::events::{
    CommandFeedback, CommandInvocation, CommandOrigin, CommandRequestContext, RawCommandInput,
};
use sc_ecs::async_manager::SCECSAsync;
use sc_ecs::params::event::EventReader;
use sc_ecs::world::World;

use crate::player_connection::{PlayerConnection, PlayerConnectionStatus};
use crate::protocol::client::command::CommandRequest;
use crate::protocol::recv::MinecraftPacketReceiver;
use crate::protocol::server::command::{CommandOutput, CommandOutputMessage};
use crate::utils::ConnectionThreadManager;

pub(crate) fn command_request(
    world: World,
    mut event_reader: EventReader<MinecraftPacketReceiver<CommandRequest>>,
) {
    for event in event_reader.read() {
        let entity = event.entity;
        let Some(connection) = world.get_component::<PlayerConnection>(&entity) else {
            continue;
        };
        if connection.get_status() != PlayerConnectionStatus::InGame {
            continue;
        }
        world.send_event(RawCommandInput {
            origin: CommandOrigin::Player(entity),
            raw: event.packet.command.clone(),
            request: Some(CommandRequestContext {
                origin_type: 0, // Player-issued command origin (PLAYER)
                uuid: event.packet.uuid,
                request_id: event.packet.request_id.clone(),
            }),
        });
    }
}

pub(crate) fn command_feedback(world: World, mut event_reader: EventReader<CommandFeedback>) {
    for feedback in event_reader.read() {
        let CommandOrigin::Player(entity) = feedback.origin else {
            continue; // Console feedback is handled by the sc_command logging system
        };
        let Some(request) = feedback.request.clone() else {
            continue;
        };
        let messages = feedback.messages.clone();
        let success = feedback.success;
        let world = world.clone();
        let manager_world = world.clone();
        let handle = SCECSAsync::runtime().spawn(async move {
            if let Some(connection) = world.get_component::<PlayerConnection>(&entity) {
                // CommandOutputPacket with the origin echoed back:
                // CommandOriginData(PLAYER, uuid, requestId, playerId=-1), ALL_OUTPUT.
                // (Previously fell back to TextPacket after an origin-encoding mismatch; the
                // standard receipt path is restored.)
                let _ = connection
                    .send_packet(
                        CommandOutput {
                            origin_type: "Player".to_string(),
                            uuid: request.uuid,
                            request_id: request.request_id,
                            player_id: -1,
                            output_type: CommandOutput::TYPE_ALL_OUTPUT,
                            success_count: success as u32,
                            messages: messages
                                .into_iter()
                                .map(|text| CommandOutputMessage {
                                    success,
                                    // Non-translated text goes in message_id: shown verbatim when no key matches.
                                    message_id: text,
                                    parameters: Vec::new(),
                                })
                                .collect(),
                            data_set: String::new(),
                        },
                        true,
                    )
                    .await;
            }
        });
        if let Some(mut manager) = manager_world.get_resource_mut::<ConnectionThreadManager>() {
            manager.insert(entity, handle);
        }
    }
}

/// 执行 /gamemode：切换玩家游戏模式并同步客户端。
///
/// 用法：`/gamemode <survival|creative|adventure|spectator> [player]`。
/// 接受原版别名（`Gamemode::from_str`：0/s、1/c、2/a、6/sp）。
/// 未指定目标时切换自己（玩家发起）；控制台必须指定目标。
/// 修改他人需要发起者是 OP（`MinecraftClient.data.is_op`）；
/// 修改自己始终允许，便于单元与集成测试。
///
/// Runs /gamemode: switches a player game mode and syncs the client.
///
/// Usage: `/gamemode <survival|creative|adventure|spectator> [player]`.
/// Accepts vanilla aliases (`Gamemode::from_str`: 0/s, 1/c, 2/a, 6/sp).
/// Without a target, switches self (player-issued); console must name a target.
/// Changing someone else requires the invoker to be OP (`MinecraftClient.data.is_op`);
/// changing self is allowed to ease unit/integration testing.
pub(crate) fn gamemode_command(world: World, mut reader: EventReader<CommandInvocation>) {
    use sc_entity::player::adventure_settings::{AdventureSettings, AdventureSettingsType};
    use sc_utils::components::DisplayName;
    use sc_utils::game::client::MinecraftClient;
    use sc_utils::game::gamemode::Gamemode;

    for invocation in reader.read() {
        if invocation.command != "gamemode" {
            continue;
        }
        let Some(mode) = invocation
            .args
            .first()
            .and_then(|arg| Gamemode::from_str(arg))
        else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Usage: /gamemode <survival|creative|adventure|spectator> [player]",
            ));
            continue;
        };

        // Target resolution: a name finds an online player by DisplayName; unnamed means the invoker.
        let target = if let Some(name) = invocation.args.get(1) {
            find_player_by_name(&world, name)
        } else if let CommandOrigin::Player(entity) = invocation.origin {
            Some(entity)
        } else {
            None
        };
        let Some(target) = target else {
            let message = if invocation.args.len() >= 2 {
                format!("Player '{}' not found.", invocation.args[1])
            } else {
                "Specify a player: /gamemode <mode> <player>".to_string()
            };
            world.send_event(CommandFeedback::error_from(invocation, message));
            continue;
        };

        // Changing others requires OP; changing self is allowed.
        if let CommandOrigin::Player(invoker) = invocation.origin {
            if invoker != target
                && !world
                    .get_component::<MinecraftClient>(&invoker)
                    .is_some_and(|client| client.data.read().is_op)
            {
                world.send_event(CommandFeedback::error_from(
                    invocation,
                    "You do not have permission to change another player's game mode.",
                ));
                continue;
            }
        }

        let target_name = world
            .get_component::<DisplayName>(&target)
            .map(|name| name.0.clone())
            .unwrap_or_else(|| format!("{target:?}"));
        let Some(client) = world.get_component::<MinecraftClient>(&target) else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                format!("Player '{target_name}' is not ready."),
            ));
            continue;
        };
        if client.data.read().gamemode == mode {
            world.send_event(CommandFeedback::success_from(
                invocation,
                format!("{target_name} is already in {} mode.", mode.as_str()),
            ));
            continue;
        }
        client.data.write().gamemode = mode;
        if let Some(settings) = world.get_component::<AdventureSettings>(&target) {
            settings
                .set(
                    AdventureSettingsType::WorldImmutable,
                    mode.is_adventure() || mode.is_spectator(),
                )
                .set(
                    AdventureSettingsType::WorldBuilder,
                    !mode.is_adventure() && !mode.is_spectator(),
                )
                .set(
                    AdventureSettingsType::AllowFlight,
                    mode.is_creative() || mode.is_spectator(),
                )
                .set(AdventureSettingsType::NoClip, mode.is_spectator())
                .set(AdventureSettingsType::Flying, mode.is_spectator());
        }

        world.send_event(CommandFeedback::success_from(
            invocation,
            format!("Set game mode to {} for {}.", mode.as_str(), target_name),
        ));

        // Protocol sync: SetPlayerGameType(0x3e) + UpdateAbilities/UpdateAdventureSettings.
        let world_clone = world.clone();
        let manager_world = world.clone();
        let gamemode_id = mode.to_i32();
        let handle = SCECSAsync::runtime().spawn(async move {
            let Some(connection) = world_clone.get_component::<PlayerConnection>(&target) else {
                return;
            };
            let _ = connection
                .send_packet(
                    crate::protocol::server::game::SetPlayerGameType {
                        gamemode: gamemode_id,
                    },
                    true,
                )
                .await;
            if let Some(settings) = world_clone.get_component::<AdventureSettings>(&target) {
                use crate::utils::adventure_settings::SCNetworkAdventureSettings;
                settings.update().await;
            }
        });
        if let Some(mut manager) = manager_world.get_resource_mut::<ConnectionThreadManager>() {
            manager.insert(target, handle);
        }
    }
}

/// 按名称查找在线玩家（不区分大小写）。
///
/// Finds an online player by name (case-insensitive).
fn find_player_by_name(world: &World, name: &str) -> Option<sc_ecs::entity::EntityId> {
    use sc_utils::components::DisplayName;
    for entity in world.entities_with_component::<PlayerConnection>() {
        if world
            .get_component::<DisplayName>(&entity)
            .is_some_and(|display| display.0.eq_ignore_ascii_case(name))
        {
            return Some(entity);
        }
    }
    None
}

/// 执行 /give：发放版本包物品并做权威槽位同步。
///
/// 玩家：`/give <item> [count]` 以自己为目标；控制台：`give <player> <item>
/// [count]` 按显示名（不区分大小写）指定目标。裸名称默认使用 minecraft 命名空间。
/// 数量限制在 1..=64。
///
/// 本处理器位于网络层：发放过程会触及实体组件，而组件不跨越 cdylib 边界
/// （插件侧的 `Any` downcast 会失败）。在玩家权限组件落地之前，权限保持 `Any`，
/// 届时收紧为 Host/Admin。
///
/// Runs /give: testing grant of version-pack items with authoritative slot sync.
///
/// Players: `/give <item> [count]` targets self; console: `give <player>
/// <item> [count]` targets by display name (case-insensitive). Bare names
/// default to the minecraft namespace. Count clamps to 1..=64.
///
/// The grant touches entity components, which do not cross the cdylib boundary
/// (`Any` downcast fails plugin-side), so this handler lives in the network
/// layer. Permission stays `Any` until the player permission component lands;
/// tighten to Host/Admin then.
pub(crate) fn give_command(world: World, mut reader: EventReader<CommandInvocation>) {
    use sc_command::events::CommandOrigin;
    for invocation in reader.read() {
        if invocation.command != "give" {
            continue;
        }
        // Players give to themselves; console names a target player.
        let (target, item_index) = match invocation.origin {
            CommandOrigin::Player(entity) => (Some(entity), 0),
            CommandOrigin::Console => match invocation.args.as_slice() {
                [_, _, ..] => {
                    let name = &invocation.args[0];
                    match find_player_by_name(&world, name) {
                        Some(entity) => (Some(entity), 1),
                        None => {
                            world.send_event(CommandFeedback::error_from(
                                invocation,
                                format!("no online player named {name}"),
                            ));
                            continue;
                        }
                    }
                }
                _ => {
                    world.send_event(CommandFeedback::error_from(
                        invocation,
                        "Usage: /give <player> <item> [count]",
                    ));
                    continue;
                }
            },
        };
        let (Some(target), Some(name)) = (target, invocation.args.get(item_index)) else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Usage: /give <item> [count]",
            ));
            continue;
        };
        let count: u16 = invocation
            .args
            .get(item_index + 1)
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(1)
            .clamp(1, 64);
        give_to(&world, invocation, target, name, count);
    }
}

fn give_to(
    world: &World,
    invocation: &CommandInvocation,
    target: sc_ecs::entity::EntityId,
    name: &str,
    count: u16,
) {
    // Bare names default to the minecraft namespace (`coal` ==
    // `minecraft:coal`), matching vanilla command UX.
    let identifier = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    let (Some(inventory), Some(items)) = (
        world.get_component::<sc_item::PlayerInventory>(&target),
        world.get_resource::<sc_item::ItemRegistry>(),
    ) else {
        world.send_event(CommandFeedback::error_from(
            invocation,
            "give failed: inventory or item registry missing",
        ));
        return;
    };
    let Some(runtime_id) = items.runtime_id_by_name(&identifier) else {
        world.send_event(CommandFeedback::error_from(
            invocation,
            format!("unknown item: {identifier}"),
        ));
        return;
    };
    let stack = items.create_stack(runtime_id, count);
    let (leftover, changed) = inventory.insert_tracked(stack, &items);
    // Authoritative slot sync (same intent the pickup path uses, so the
    // client sees new items without reopening the inventory).
    let runtime = world
        .get_component::<sc_entity::MinecraftEntityId>(&target)
        .map(|actor| actor.0);
    if let (Some(runtime), Some(mut outbox)) = (
        runtime,
        world.get_resource_mut::<sc_game::net::NetworkOutbox>(),
    ) {
        let mut publisher = sc_game::net::IntentPublisher::new(&mut outbox).with_world(world);
        for slot in changed {
            if let Some(current) = inventory.get(slot) {
                publisher.publish(sc_game::net::UpdateInventorySlot {
                    entity_id: runtime,
                    slot: slot as u8,
                    stack: current,
                });
            }
        }
    }
    if leftover > 0 {
        world.send_event(CommandFeedback::error_from(
            invocation,
            format!("inventory full, {leftover} x {identifier} left"),
        ));
    } else {
        log::info!("[Server] gave {count} x {identifier}");
        world.send_event(CommandFeedback::success_from(
            invocation,
            format!("gave {count} x {identifier}"),
        ));
    }
}

/// 执行 /summon：解析参数并调用游戏域生成服务。
///
/// 与 `/give` 同一个理由放在宿主侧：生成会触及实体组件，而组件不跨 cdylib 边界
/// （插件侧 `Any` 向下转型失败）。生成的**语义本体**在
/// `sc_game::entity::spawn_entity`，刷怪蛋路径共用同一函数，此处只做
/// “解析参数 + 取发起者位置 + 反馈”。
///
/// Runs /summon: parses the arguments and calls the game-domain spawn service.
///
/// Host-side for the same reason as /give: spawning touches entity components,
/// which do not cross the cdylib boundary. The spawn semantics themselves live in
/// `sc_game::entity::spawn_entity` (shared with the spawn-egg path); this handler
/// only parses arguments, resolves the invoker position and reports feedback.
pub(crate) fn summon_command(world: World, mut reader: EventReader<CommandInvocation>) {
    use sc_entity::motion::Transform;
    use sc_game::entity::{spawn_entity, SpawnRequest, SpawnSource};
    use sc_utils::game::client::MinecraftClient;

    for invocation in reader.read() {
        if invocation.command != "summon" {
            continue;
        }
        // Origin: a player spawns at their own feet, the console uses the default
        // world spawn (it has no position of its own).
        let (origin_world, base_position, base_yaw, is_op) = match invocation.origin {
            CommandOrigin::Player(entity) => {
                let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(&entity)
                else {
                    world.send_event(CommandFeedback::error_from(
                        invocation,
                        "You are not in a world yet.",
                    ));
                    continue;
                };
                let Some(transform) = world.get_component::<Transform>(&entity) else {
                    world.send_event(CommandFeedback::error_from(
                        invocation,
                        "Your position is not known yet.",
                    ));
                    continue;
                };
                let state = transform.read();
                (
                    world_id.as_ref().clone(),
                    state.position,
                    state.rotation.yaw,
                    world
                        .get_component::<MinecraftClient>(&entity)
                        .is_some_and(|client| client.data.read().is_op),
                )
            }
            CommandOrigin::Console => match console_spawn_point(&world) {
                Some(point) => (point.0, point.1, 0.0, true),
                None => {
                    world.send_event(CommandFeedback::error_from(
                        invocation,
                        "No default world is mounted; give explicit coordinates: /summon <entity> <x y z>",
                    ));
                    continue;
                }
            },
        };
        // The command is an operator tool until the player permission component
        // lands (then tighten the registered level instead of this check).
        if !is_op {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "You do not have permission to use /summon.",
            ));
            continue;
        }
        let parsed = match parse_summon_args(&invocation.args, base_position, base_yaw) {
            Ok(parsed) => parsed,
            Err(usage) => {
                world.send_event(CommandFeedback::error_from(invocation, usage));
                continue;
            }
        };
        let Some(mut outbox) = world.get_resource_mut::<sc_game::net::NetworkOutbox>() else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "summon failed: network outbox missing",
            ));
            continue;
        };
        let position = parsed.position.unwrap_or(base_position);
        let yaw = parsed.yaw.unwrap_or(base_yaw);
        let request = SpawnRequest {
            world_id: origin_world,
            identifier: parsed.identifier,
            position,
            rotation: sc_entity::motion::Rotation::new(yaw, 0.0, yaw),
            velocity: sc_entity::motion::Velocity::default(),
            name_tag: parsed.name_tag,
            source: SpawnSource::Summon,
        };
        let mut publisher = sc_game::net::IntentPublisher::new(&mut outbox).with_world(&world);
        match spawn_entity(&world, &mut publisher, request) {
            Ok(spawned) => {
                log::info!("[Server] summoned entity {}", spawned.runtime_id);
                world.send_event(CommandFeedback::success_from(
                    invocation,
                    format!(
                        "Summoned {} at {:.1}, {:.1}, {:.1}",
                        spawned.identifier, position.x, position.y, position.z
                    ),
                ));
            }
            Err(error) => {
                world.send_event(CommandFeedback::error_from(invocation, spawn_error_text(&error)));
            }
        }
    }
}

/// `/summon` 的解析结果（`position`/`yaw` 为 `None` 时取发起者姿态）。
///
/// Parsed `/summon` arguments (`None` position/yaw fall back to the invoker).
#[derive(Clone, Debug, PartialEq)]
struct SummonArgs {
    /// 实体标识符（原样；命名空间由生成服务补全）。
    ///
    /// Entity identifier as typed (the spawn service completes the namespace).
    identifier: String,
    position: Option<sc_entity::motion::Position>,
    yaw: Option<f32>,
    name_tag: Option<String>,
}

/// 解析 `/summon` 参数（纯函数，不访问 World，便于单测）。
///
/// Parses `/summon` arguments (pure; no World access, unit-testable).
///
/// 语法：`/summon <entityType> [x y z] [yRot] [nameTag]`。
/// - 坐标支持绝对值与 `~` 相对值，且**必须三个一起出现**（部分坐标是错误，不猜）；
/// - `^` 局部坐标不支持，显式报错而不是当成名字；
/// - yaw 是一个可解析为浮点数的 token；其后的剩余 token 用空格拼回显示名
///   （分发层已做引号分词，因此带空白的名字是一个 token）。
///
/// Syntax: `/summon <entityType> [x y z] [yRot] [nameTag]`.
/// - coordinates accept absolute and `~`-relative values and must appear as all
///   three (a partial position is an error, never guessed);
/// - `^` local coordinates are unsupported and reported, not treated as a name;
/// - yaw is one float-parseable token; the rest is joined with spaces into the
///   display name (dispatch is quote-aware, so a spaced name arrives as one token).
///
/// - `args`: 分发后的参数 token
/// - `base`: 发起者脚部坐标（`~` 的基准）
/// - `base_yaw`: 发起者朝向（未给 yRot 时沿用）
fn parse_summon_args(
    args: &[String],
    base: sc_entity::motion::Position,
    base_yaw: f32,
) -> Result<SummonArgs, String> {
    let usage = "Usage: /summon <entity> [x y z] [yRot] [nameTag]";
    let Some(identifier) = args.first().map(|token| token.trim()).filter(|token| !token.is_empty()) else {
        return Err(usage.to_string());
    };
    let mut index = 1usize;
    let mut position = None;
    let mut yaw = None;
    if let Some(first) = args.get(index) {
        if first.starts_with('^') {
            return Err("local coordinates (^) are not supported; use absolute or ~ values".to_string());
        }
        let coord_like = args[index..]
            .iter()
            .take(3)
            .all(|token| is_coord_token(token));
        if coord_like && args.len() >= index + 3 {
            let x = parse_coord(&args[index], base.x)?;
            let y = parse_coord(&args[index + 1], base.y)?;
            let z = parse_coord(&args[index + 2], base.z)?;
            position = Some(sc_entity::motion::Position::new(x, y, z));
            index += 3;
        } else if is_coord_token(first) {
            return Err("spawnPos needs all three of x, y and z".to_string());
        }
    }
    if let Some(token) = args.get(index) {
        if let Ok(value) = token.parse::<f32>() {
            yaw = Some(value);
            index += 1;
        }
    }
    let name_tag = if index < args.len() {
        let joined = args[index..].join(" ");
        let trimmed = joined.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    } else {
        None
    };
    Ok(SummonArgs {
        identifier: identifier.to_string(),
        position,
        yaw: yaw.or(Some(base_yaw)).filter(|value| *value != base_yaw),
        name_tag,
    })
}

/// 标准化 `/dimension` 维度标识符（支持短别名与数字 0/1/2）。
fn normalize_dimension_identifier(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "overworld" => "minecraft:overworld".to_string(),
        "1" | "nether" | "the_nether" => "minecraft:the_nether".to_string(),
        "2" | "end" | "the_end" => "minecraft:the_end".to_string(),
        other if other.contains(':') => other.to_string(),
        other => format!("minecraft:{other}"),
    }
}

/// 执行 `/dimension <identifier> [worldGroup]`：跨维度或跨世界组发起五阶段安全传送。
pub(crate) fn dimension_command(world: World, mut reader: EventReader<CommandInvocation>) {
    use sc_entity::motion::{Position, Transform};
    use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

    for invocation in reader.read() {
        if invocation.command != "dimension" {
            continue;
        }
        let target = match invocation.origin {
            CommandOrigin::Player(entity) => entity,
            CommandOrigin::Console => {
                world.send_event(CommandFeedback::error_from(
                    invocation,
                    "Console cannot use /dimension without an in-game player origin.",
                ));
                continue;
            }
        };
        let Some(raw_ident) = invocation.args.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Usage: /dimension <identifier> [worldGroup]",
            ));
            continue;
        };
        let Some(src_world_id) = world
            .get_component::<MinecraftWorldId>(&target)
            .map(|id| (*id).clone())
        else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Player has no bound source world.",
            ));
            continue;
        };
        let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "World manager is unavailable.",
            ));
            continue;
        };
        let Some(src_world) = manager.get_world(&src_world_id) else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Source world instance is no longer loaded.",
            ));
            continue;
        };

        let target_group = if let Some(group_name) = invocation.args.get(1) {
            let Some(group) = manager.get_group_by_name(group_name) else {
                world.send_event(CommandFeedback::error_from(
                    invocation,
                    format!("Unknown world group '{group_name}'."),
                ));
                continue;
            };
            group
        } else {
            let Some(group) = manager.group_of_world(&src_world_id) else {
                world.send_event(CommandFeedback::error_from(
                    invocation,
                    "Source world has no parent world group.",
                ));
                continue;
            };
            group
        };

        let normalized = normalize_dimension_identifier(raw_ident);
        let resolved_space_id = target_group
            .space_id_of(&normalized)
            .or_else(|| target_group.space_id_of(raw_ident))
            .or_else(|| {
                if !raw_ident.contains(':') {
                    target_group
                        .spaces_by_identifier
                        .iter()
                        .find(|(ident, _)| ident.rsplit(':').next() == Some(raw_ident))
                        .map(|(_, id)| id)
                } else {
                    None
                }
            });

        let Some(dst_id) = resolved_space_id.cloned() else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                format!(
                    "Dimension '{normalized}' is not mounted in group '{}'.",
                    target_group.name
                ),
            ));
            continue;
        };
        if dst_id == src_world_id {
            world.send_event(CommandFeedback::error_from(
                invocation,
                format!(
                    "Already in dimension '{}' (group '{}').",
                    src_world.dimension_identifier(),
                    target_group.name
                ),
            ));
            continue;
        }
        let Some(dst_world) = manager.get_world(&dst_id) else {
            world.send_event(CommandFeedback::error_from(
                invocation,
                "Destination world instance is unavailable.",
            ));
            continue;
        };

        let current_pos = world
            .get_component::<Transform>(&target)
            .map(|t| t.inner.read().position)
            .unwrap_or_else(|| Position::new(0.0, 64.0, 0.0));

        let same_group = src_world.group_id == dst_world.group_id;
        let is_end_involvement = src_world.dimension_identifier() == "minecraft:the_end"
            || dst_world.dimension_identifier() == "minecraft:the_end";
        let target_position = if same_group && !is_end_involvement {
            let eff_scale = |w: &sc_world::world::MinecraftWorld| -> f64 {
                if w.dimension_identifier() == "minecraft:the_nether" {
                    target_group
                        .policy
                        .nether_scale_override
                        .unwrap_or(w.dimension_type.coordinate_scale)
                        .max(0.001)
                } else {
                    w.dimension_type.coordinate_scale.max(0.001)
                }
            };
            let ratio = eff_scale(src_world) / eff_scale(dst_world);
            let (min_y, max_y) = dst_world.vertical_bounds();
            Position::new(
                ((current_pos.x as f64) * ratio) as f32,
                current_pos
                    .y
                    .clamp(min_y as f32 + 1.0, (max_y - 2).max(min_y + 1) as f32),
                ((current_pos.z as f64) * ratio) as f32,
            )
        } else {
            let spawn = dst_world.get_safe_spawn_position();
            Position::new(spawn.x, spawn.y, spawn.z)
        };

        let dst_ident = dst_world.dimension_identifier().to_string();
        let group_name = target_group.name.clone();
        drop(manager);

        world.send_event(sc_game::TransferRequest {
            entity: target,
            target_space_id: dst_id,
            target_position,
            yaw: None,
            pitch: None,
            respawn: false,
        });
        world.send_event(CommandFeedback::success_from(
            invocation,
            format!(
                "Transferring to {dst_ident} in group '{group_name}' ({:.1}, {:.1}, {:.1})...",
                target_position.x, target_position.y, target_position.z
            ),
        ));
    }
}

/// 该 token 是否像坐标：`~` 前缀或可解析为 `f32`。
///
/// Whether a token looks like a coordinate: a `~` prefix or an `f32`.
fn is_coord_token(token: &str) -> bool {
    token.starts_with('~') || token.parse::<f32>().is_ok()
}

/// 解析一个坐标分量（绝对值或 `~` 相对值）。
///
/// Parses one coordinate component (absolute or `~`-relative).
///
/// - `token`: 待解析 token
/// - `base`: 相对坐标的基准
fn parse_coord(token: &str, base: f32) -> Result<f32, String> {
    if let Some(offset) = token.strip_prefix('~') {
        if offset.is_empty() {
            return Ok(base);
        }
        return offset
            .parse::<f32>()
            .map(|value| base + value)
            .map_err(|_| format!("invalid relative coordinate '{token}'"));
    }
    token
        .parse::<f32>()
        .map_err(|_| format!("invalid coordinate '{token}'"))
}

/// 控制台发起时的默认生成点（主世界安全出生点）。
///
/// Default console spawn point (the overworld safe spawn).
///
/// - `world`: ECS 世界
fn console_spawn_point(world: &World) -> Option<(sc_world::manager::MinecraftWorldId, sc_entity::motion::Position)> {
    use sc_utils::world::r#type::WorldType;
    let manager = world.get_resource::<sc_world::manager::MinecraftWorldManager>()?;
    let world_ref = manager
        .get_worlds_by_type(&WorldType::Overworld)
        .into_iter()
        .next()?;
    let spawn = world_ref.get_safe_spawn_position();
    Some((
        world_ref.world_id.clone(),
        sc_entity::motion::Position::new(spawn.x, spawn.y, spawn.z),
    ))
}

/// 把生成失败原因翻译成玩家可读文案。
///
/// Turns a spawn failure into player-readable text.
fn spawn_error_text(error: &sc_game::entity::SpawnError) -> String {
    use sc_game::entity::SpawnError;
    match error {
        SpawnError::UnknownEntity(identifier) => format!("Unknown entity: {identifier}"),
        SpawnError::NotSummonable(identifier) => {
            format!("{identifier} cannot be summoned (is_summonable is false)")
        }
        SpawnError::WorldNotLoaded => "No world is loaded for this spawn".to_string(),
        SpawnError::OutOfWorld => "Cannot summon outside of the world".to_string(),
        SpawnError::ChunkNotLoaded => "Cannot summon here: the chunk is not loaded".to_string(),
        SpawnError::EntityBudgetExhausted { current, limit } => {
            format!("Cannot summon: entity limit reached ({current}/{limit})")
        }
        SpawnError::OutboxBusy => {
            "The server is saturated; try again in a moment".to_string()
        }
        SpawnError::RegistryUnavailable => "Entity registry unavailable".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::app::App;

    /// 走完整的宿主链路（SCConnectionUpdate 上分发 -> SCEventUpdate 上执行 give），
    /// 要求产生玩家反馈并更新背包。
    ///
    /// Drives the real host chain (dispatch on SCConnectionUpdate ->
    /// give on SCEventUpdate) and requires player feedback plus inventory.
    #[test]
    fn give_flows_from_raw_input_to_feedback_and_inventory() {
        use sc_command::events::RawCommandInput;
        use sc_ecs::event::reader::ManualEventReader;
        use sc_ecs::event::Events;

        let app = App::new();
        app.add_plugins(sc_utils::schedule::SCSchedulePlugin);
        app.add_plugins(sc_command::SCCommandPlugin);
        app.add_systems(sc_utils::schedule::SCEventUpdate, give_command);

        let items = sc_item::ItemRegistry::new();
        items.upsert(sc_item::ItemDefinition::new(5, "minecraft:potato"));
        app.world().insert_resource(items);
        app.world()
            .insert_resource(sc_game::net::NetworkOutbox::with_limits(64, 64, usize::MAX));

        let entity = app.world().spawn(sc_item::PlayerInventory::new(36));
        app.world()
            .add_component(&entity, sc_entity::MinecraftEntityId(7));

        // Build queued plugins (registers schedules/events), like the
        // production runner does before the tick loop. The first update
        // runs startup schedules only, and each tick swaps event buffers,
        // so the input must be sent after a warmup tick: otherwise it is
        // dropped before the main schedules ever see it.
        app.finish();
        app.cleanup();
        app.update();
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(entity),
            raw: "/give potato 2".to_string(),
            request: None,
        });
        app.update();
        app.update();

        let invocations = app
            .world()
            .get_resource::<Events<sc_command::events::CommandInvocation>>()
            .expect("invocation events");
        let mut ireader = ManualEventReader::default();
        let seen: Vec<String> = ireader
            .read(&invocations)
            .map(|event| event.command.clone())
            .collect();
        assert!(
            seen.iter().any(|command| command == "give"),
            "dispatch must produce a give invocation, saw {seen:?}",
        );

        let feedback = app
            .world()
            .get_resource::<Events<CommandFeedback>>()
            .expect("feedback events");
        let mut reader = ManualEventReader::default();
        let messages: Vec<String> = reader
            .read(&feedback)
            .flat_map(|event| event.messages.clone())
            .collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("gave 2 x minecraft:potato")),
            "player must see give feedback, got {messages:?}",
        );

        let inventory = app
            .world()
            .get_component::<sc_item::PlayerInventory>(&entity)
            .expect("inventory");
        let stack = inventory.get(0).expect("given slot");
        assert_eq!(stack.runtime_id, 5);
        assert_eq!(stack.count, 2);
    }

    /// `/summon` 参数解析：绝对/相对坐标、缺 yaw、带空格的名字、局部坐标拒绝。
    ///
    /// Argument parsing: absolute and relative coordinates, missing yaw, spaced
    /// names, and the rejected `^` local form.
    #[test]
    fn parse_summon_arguments() {
        use sc_entity::motion::Position;
        let base = Position::new(10.0, 64.0, -3.0);
        let args = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| value.to_string()).collect()
        };

        let parsed = parse_summon_args(&args(&["zombie"]), base, 30.0).expect("bare form");
        assert_eq!(parsed.identifier, "zombie");
        assert_eq!(parsed.position, None);
        assert_eq!(parsed.yaw, None, "no yRot means the invoker yaw is reused");
        assert_eq!(parsed.name_tag, None);

        let parsed =
            parse_summon_args(&args(&["zombie", "1", "2", "3"]), base, 30.0).expect("absolute");
        assert_eq!(parsed.position, Some(Position::new(1.0, 2.0, 3.0)));

        let parsed =
            parse_summon_args(&args(&["zombie", "~", "~1", "~-0.5", "-90"]), base, 30.0)
                .expect("relative plus yaw");
        assert_eq!(parsed.position, Some(Position::new(10.0, 65.0, -3.5)));
        assert_eq!(parsed.yaw, Some(-90.0));

        let parsed = parse_summon_args(&args(&["zombie", "Bob"]), base, 0.0).expect("name only");
        assert_eq!(parsed.name_tag.as_deref(), Some("Bob"));
        assert_eq!(parsed.position, None);

        let parsed =
            parse_summon_args(&args(&["zombie", "~", "~", "~", "0", "Mad Bob"]), base, 0.0)
                .expect("full form");
        assert_eq!(parsed.name_tag.as_deref(), Some("Mad Bob"));

        // A partial position is an error, never a guess; `^` is reported, not
        // silently treated as a name.
        assert!(parse_summon_args(&args(&["zombie", "~", "~"]), base, 0.0).is_err());
        assert!(parse_summon_args(&args(&["zombie", "^1", "2", "3"]), base, 0.0).is_err());
        assert!(parse_summon_args(&args(&[]), base, 0.0).is_err());
    }

    /// 两个可召唤性不同的实体定义。
    ///
    /// Two entity definitions with different summonability.
    fn entity_definitions() -> std::collections::HashMap<String, sc_packloader::entity::MinecraftEntitySpawner>
    {
        let mut entities = std::collections::HashMap::new();
        for (identifier, summonable) in [("minecraft:zombie", true), ("minecraft:phantom", false)] {
            let spawner: sc_packloader::entity::MinecraftEntitySpawner =
                serde_json::from_value(serde_json::json!({
                    "description": {
                        "identifier": identifier,
                        "is_summonable": summonable,
                        "is_spawnable": summonable
                    },
                    "components": {
                        "minecraft:collision_box": { "width": 0.6, "height": 1.9 },
                        "minecraft:health": { "max": 20, "value": 20 }
                    }
                }))
                .expect("entity spawner");
            entities.insert(identifier.to_string(), spawner);
        }
        entities
    }

    /// 已挂载且目标区块已加载的世界管理器。
    ///
    /// A world manager whose target chunk is loaded.
    fn loaded_world_manager() -> (
        sc_world::manager::MinecraftWorldId,
        sc_world::manager::MinecraftWorldManager,
    ) {
        use sc_world::chunk::ChunkPosition;
        use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
        let provider = WorldChunkProvider::new(std::sync::Arc::new(EmptyWorldStorage));
        provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
            .expect("chunk inserted");
        let mut manager = sc_world::manager::MinecraftWorldManager::new();
        let world_id = manager.push_world(
            sc_utils::world::r#type::WorldType::Overworld,
            sc_world::world::MinecraftWorld::new(
                sc_world::manager::MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                sc_utils::world::data::MinecraftWorldData {
                    world_type: Some(sc_utils::world::r#type::WorldType::Overworld),
                    ..Default::default()
                },
                provider,
            ),
        );
        (world_id, manager)
    }

    /// 组装一个最小可用的宿主 World，并返回（玩家实体, 世界 id）。
    ///
    /// Builds a minimal host World and returns the (player, world id).
    fn summon_test_app(is_op: bool) -> (App, sc_ecs::entity::EntityId, sc_world::manager::MinecraftWorldId)
    {
        use sc_entity::motion::{Position, Rotation, Transform};
        use sc_utils::game::client::MinecraftClient;

        let app = App::new();
        app.add_plugins(sc_utils::schedule::SCSchedulePlugin);
        app.add_plugins(sc_command::SCCommandPlugin);
        app.add_systems(sc_utils::schedule::SCEventUpdate, summon_command);

        let mut runtime_manager =
            sc_packloader::version_control::runtime::MinecraftRuntimeManager::new(Vec::new());
        runtime_manager.push_entity_map(entity_definitions());
        app.world().insert_resource(runtime_manager);
        app.world()
            .insert_resource(sc_entity::manager::MinecraftEntitiesManager::new());
        app.world()
            .insert_resource(sc_game::net::NetworkOutbox::default());
        let (world_id, manager) = loaded_world_manager();
        app.world().insert_resource(manager);

        let player = app.world().spawn((
            Transform::new(Position::new(0.5, 70.0, 0.5), Rotation::new(45.0, 0.0, 45.0)),
            world_id.clone(),
        ));
        // 发起者必须真的持有脚下区块：介绍事实定向发给“看得见的人”。
        // The invoker must actually hold its own chunk: intros go to those who see it.
        make_viewer(app.world(), &player, 500);
        let mut data = sc_utils::world::client_data::MinecraftClientData::default();
        data.is_op = is_op;
        app.world()
            .add_component(&player, MinecraftClient::new(player, app.world().clone(), data));
        (app, player, world_id)
    }

    /// 把玩家变成“已收到目标区块”的观察者（可见性收窄后这是发事实的前提）。
    ///
    /// Turns a player into a viewer that already holds the target chunk (required for
    /// any fact to go out once delivery is narrowed to visibility).
    ///
    /// - `world`: 根 World
    /// - `player`: 玩家实体
    /// - `runtime_id`: 玩家 runtime id
    fn make_viewer(world: &sc_ecs::world::World, player: &sc_ecs::entity::EntityId, runtime_id: u64) {
        use sc_world::chunk::ChunkPosition;
        use sc_world::chunk_view::{AdmittedChunkBaseline, ChunkView};
        use sc_world::storage::ChunkKey;
        let world_id = world
            .get_component::<sc_world::manager::MinecraftWorldId>(player)
            .expect("world id")
            .as_ref()
            .clone();
        let view = ChunkView::new(world_id, 0, 2, ChunkPosition::new(0, 0));
        view.write().delivery_ledger.insert(
            ChunkKey::new(0, ChunkPosition::new(0, 0)),
            AdmittedChunkBaseline {
                incarnation: 1,
                generation: 1,
            },
        );
        world.add_component(player, view);
        world.add_component(player, sc_entity::MinecraftEntityId(runtime_id));
    }

    /// 读走全部反馈文案。
    ///
    /// Drains every feedback message.
    fn feedback_messages(app: &App) -> Vec<String> {
        use sc_ecs::event::reader::ManualEventReader;
        use sc_ecs::event::Events;
        let feedback = app.world().get_resource::<Events<CommandFeedback>>().expect("events");
        let mut reader = ManualEventReader::default();
        reader.read(&feedback).flat_map(|event| event.messages.clone()).collect()
    }

    /// 宿主链路：RawCommandInput -> dispatch -> summon_command -> 实体 + 反馈。
    ///
    /// Host chain: RawCommandInput -> dispatch -> summon_command -> entity + feedback.
    #[test]
    fn summon_flows_from_raw_input_to_entity_and_feedback() {
        use sc_command::events::RawCommandInput;
        use sc_entity::motion::Transform;
        use sc_entity::{MinecraftEntityId, EntityNameTag};
        use sc_utils::game::client::MinecraftClient;

        let (app, player, _world_id) = summon_test_app(true);
        app.finish();
        app.cleanup();
        app.update();
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(player),
            raw: "/summon zombie ~ ~ ~ 90 Bob".to_string(),
            request: None,
        });
        app.update();
        app.update();

        let messages = feedback_messages(&app);
        assert!(
            messages
                .iter()
                .any(|message| message.starts_with("Summoned minecraft:zombie")),
            "summon must report success, got {messages:?}"
        );

        let mobs: Vec<sc_ecs::entity::EntityId> = app
            .world()
            .entities_with_component::<MinecraftEntityId>()
            .into_iter()
            .filter(|entity| app.world().get_component::<MinecraftClient>(entity).is_none())
            .collect();
        assert_eq!(mobs.len(), 1, "exactly one summoned mob");
        let transform = app
            .world()
            .get_component::<Transform>(&mobs[0])
            .expect("transform");
        let state = transform.read();
        assert_eq!(state.position, sc_entity::motion::Position::new(0.5, 70.0, 0.5));
        assert_eq!(
            state.rotation.yaw, 90.0,
            "an explicit yRot wins over the invoker yaw"
        );
        drop(state);
        assert_eq!(
            app.world()
                .get_component::<EntityNameTag>(&mobs[0])
                .expect("name tag")
                .text,
            "Bob"
        );
        assert_eq!(
            app.world()
                .get_resource::<sc_game::net::NetworkOutbox>()
                .expect("outbox")
                .pending(),
            1,
            "one spawn fact is queued"
        );
    }

    /// 非 OP 玩家被拒绝，且不生成任何实体。
    ///
    /// A non-OP player is refused and nothing is spawned.
    #[test]
    fn summon_requires_operator_permission() {
        use sc_command::events::RawCommandInput;
        use sc_entity::MinecraftEntityId;

        let (app, player, _world_id) = summon_test_app(false);
        app.finish();
        app.cleanup();
        app.update();
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(player),
            raw: "/summon zombie".to_string(),
            request: None,
        });
        app.update();
        app.update();

        let messages = feedback_messages(&app);
        assert!(
            messages.iter().any(|message| message.contains("permission")),
            "the operator gate must answer, got {messages:?}"
        );
        // 只数“被生成的实体”：测试玩家自己带 MinecraftEntityId（观察者身份需要）。
        // Count summoned entities only: the test player carries a MinecraftEntityId
        // itself, since being a viewer requires one.
        assert_eq!(
            app.world()
                .entities_with_component::<sc_packloader::entity::MinecraftEntity>()
                .len(),
            0,
            "a refused /summon must leave no entity behind"
        );
        assert_eq!(
            app.world()
                .get_resource::<sc_game::net::NetworkOutbox>()
                .expect("outbox")
                .pending(),
            0
        );
    }

    /// 不可召唤实体给出明确原因，且不生成实体。
    ///
    /// A non-summonable entity yields an explicit reason and spawns nothing.
    #[test]
    fn summon_reports_non_summonable_entities() {
        use sc_command::events::RawCommandInput;
        let (app, player, _world_id) = summon_test_app(true);
        app.finish();
        app.cleanup();
        app.update();
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(player),
            raw: "/summon phantom".to_string(),
            request: None,
        });
        app.update();
        app.update();
        let messages = feedback_messages(&app);
        assert!(
            messages
                .iter()
                .any(|message| message.contains("is_summonable is false")),
            "got {messages:?}"
        );
    }

    #[test]
    fn dimension_command_routes_same_and_cross_group_transfers() {
        use sc_command::events::RawCommandInput;
        use sc_ecs::event::reader::ManualEventReader;
        use sc_ecs::event::{EnumEvents, Events};
        use sc_entity::motion::{Position, Rotation, Transform};
        use sc_utils::world::data::MinecraftWorldData;
        use sc_utils::world::r#type::WorldType;
        use sc_world::dimension::{DimensionRegistrySnapshot, ProfileDomainId, WorldGroupId};
        use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager, WorldGroupPolicy};
        use sc_world::storage::{EmptyWorldStorage, WorldChunkProvider};
        use sc_world::world::MinecraftWorld;
        use std::sync::Arc;

        let app = App::new();
        app.add_plugins(sc_utils::schedule::SCSchedulePlugin);
        app.add_plugins(sc_command::SCCommandPlugin);
        sc_game::plugin::GameEvents::add_events(&app);
        app.add_systems(sc_utils::schedule::SCEventUpdate, dimension_command);

        let reg = DimensionRegistrySnapshot::vanilla_builtin();
        let mut manager = MinecraftWorldManager::new();
        let g_surv = WorldGroupId::from_group_name("survival");
        manager.ensure_group(
            g_surv,
            "survival",
            std::path::PathBuf::new(),
            WorldGroupPolicy::default(),
            true,
        );
        let g_crea = WorldGroupId::from_group_name("creative");
        manager.ensure_group(
            g_crea,
            "creative",
            std::path::PathBuf::new(),
            WorldGroupPolicy {
                profile_domain: ProfileDomainId::new("creative"),
                ..Default::default()
            },
            false,
        );

        let mk = |wtype: WorldType, name: &str, spawn: (i32, i32, i32)| {
            let mut d = MinecraftWorldData::default();
            d.world_type = Some(wtype);
            d.spawn_x = spawn.0;
            d.spawn_y = spawn.1;
            d.spawn_z = spawn.2;
            MinecraftWorld::new(
                MinecraftWorldId::random(),
                name.to_string(),
                std::path::PathBuf::new(),
                d,
                WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
            )
        };

        let ow_id = manager.push_world_in_group(
            g_surv,
            WorldType::Overworld,
            mk(WorldType::Overworld, "overworld", (0, 64, 0)),
        );
        manager.rebind_world_dimension(
            &ow_id,
            g_surv,
            reg.by_identifier("minecraft:overworld").unwrap().clone(),
        );
        let nether_id = manager.push_world_in_group(
            g_surv,
            WorldType::TheNether,
            mk(WorldType::TheNether, "nether", (0, 64, 0)),
        );
        manager.rebind_world_dimension(
            &nether_id,
            g_surv,
            reg.by_identifier("minecraft:the_nether").unwrap().clone(),
        );
        let crea_ow_id = manager.push_world_in_group(
            g_crea,
            WorldType::Overworld,
            mk(WorldType::Overworld, "creative_ow", (25, 80, -10)),
        );
        manager.rebind_world_dimension(
            &crea_ow_id,
            g_crea,
            reg.by_identifier("minecraft:overworld").unwrap().clone(),
        );
        app.insert_resource(manager);

        let player = app.world().spawn((
            ow_id,
            Transform::new(Position::new(80.0, 70.0, -160.0), Rotation::default()),
        ));

        app.finish();
        app.cleanup();
        app.update();

        let mut req_reader = ManualEventReader::<sc_game::TransferRequest>::default();

        // 1) Same-group `/dimension nether` scales Overworld coords (80, 70, -160) -> (10, 70, -20).
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(player),
            raw: "/dimension nether".to_string(),
            request: None,
        });
        app.update();
        app.update();

        let events = app.world().get_resource::<Events<sc_game::TransferRequest>>().unwrap();
        let reqs: Vec<_> = req_reader.read(&events).cloned().collect();
        drop(events);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].target_space_id, nether_id);
        assert!((reqs[0].target_position.x - 10.0).abs() < 0.01);
        assert!((reqs[0].target_position.z - (-20.0)).abs() < 0.01);

        // 2) Cross-group `/dimension overworld creative` lands at creative group's safe spawn.
        app.world().send_event(RawCommandInput {
            origin: sc_command::events::CommandOrigin::Player(player),
            raw: "/dimension overworld creative".to_string(),
            request: None,
        });
        app.update();
        app.update();

        let events = app.world().get_resource::<Events<sc_game::TransferRequest>>().unwrap();
        let reqs: Vec<_> = req_reader.read(&events).cloned().collect();
        drop(events);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].target_space_id, crea_ow_id);
    }
}
