//! 服务端权威移动推演：纯函数单步物理 + 可注入的碰撞探测。
//!
//! Server-authoritative movement simulation: a pure single-step physics update with
//! an injectable collision probe.
//!
//! 设计要点：
//! - **纯函数**：不读 ECS、不持锁、不写世界。输入 `(上一帧状态, 输入, 调参, 碰撞探测)`，
//!   输出下一帧状态。碰撞探测以闭包注入，因此单元测试不需要真实世界。
//! - **与 Bedrock 客户端同序**：姿态/意愿方向 → 加速度 → 跳跃 → 重力与阻力 →
//!   分轴扫掠（Y 先落地/顶头，再 X/Z 滑动）→ 台阶迈步。
//! - **不硬编码方块**：地面摩擦、台阶高度等全部来自 [`MoveTuning`]（未来可换成
//!   由 `BlockJsonSnapshot` 稠密列提供的数据驱动版本）。
//!
//! Design notes: a pure function (no ECS, no locks, no world writes) whose collision
//! probe is injected as a closure, so unit tests need no real world. The step order
//! matches the Bedrock client: wish direction → acceleration → jump → gravity/drag →
//! per-axis sweep (Y first, then X/Z) → step-up.

use sc_entity::motion::{Aabb, Position, Velocity};

/// 推演调参（与原版量级对齐；单位是"每 tick"）。
///
/// Simulation tuning (aligned with vanilla magnitudes; per-tick units).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveTuning {
    /// 重力加速度（每 tick 的竖直速度增量）。
    ///
    /// Gravity applied per tick to the vertical velocity.
    pub gravity: f32,
    /// 空气竖直阻力（原版 `0.98`）。
    ///
    /// Vertical air drag (vanilla `0.98`).
    pub air_drag: f32,
    /// 空气水平阻力（原版 `0.91`）。
    ///
    /// Horizontal air drag (vanilla `0.91`).
    pub horizontal_air_drag: f32,
    /// 地面水平摩擦（原版 `0.6 * 0.91`）。
    ///
    /// Ground horizontal friction (vanilla `0.6 * 0.91`).
    pub ground_friction: f32,
    /// 地面基础加速度。
    ///
    /// Base ground acceleration.
    pub walk_accel: f32,
    /// 疾跑加速度倍率。
    ///
    /// Sprint acceleration multiplier.
    pub sprint_multiplier: f32,
    /// 潜行加速度倍率。
    ///
    /// Sneak acceleration multiplier.
    pub sneak_multiplier: f32,
    /// 空中水平加速度（原版 `0.02`）。
    ///
    /// Horizontal air acceleration (vanilla `0.02`).
    pub air_accel: f32,
    /// 飞行水平加速度（对齐 Bedrock 创造飞行 `flySpeed = 0.05` 稳态约 `0.48..0.96` 格/tick）。
    ///
    /// Horizontal flight acceleration.
    pub fly_accel: f32,
    /// 飞行水平阻力。
    ///
    /// Horizontal flight drag.
    pub fly_drag: f32,
    /// 起跳初速度。
    ///
    /// Initial jump velocity.
    pub jump_velocity: f32,
    /// 飞行时的竖直速度（对齐 Bedrock 创造升降约 `0.42` 格/tick）。
    ///
    /// Vertical speed while flying.
    pub fly_vertical_speed: f32,
    /// 终端速度（竖直速度上限）。
    ///
    /// Terminal velocity (vertical speed cap).
    pub terminal_velocity: f32,
    /// 台阶迈步高度（楼梯/半砖）。
    ///
    /// Step-up height (stairs/slabs).
    pub step_height: f32,
    /// 攀爬竖直速度（梯子/脚手架）。
    ///
    /// Vertical climb speed on climbable blocks.
    pub climb_speed: f32,
    /// 流体中的竖直重力加速度。
    ///
    /// Vertical gravity inside fluids.
    pub liquid_gravity: f32,
    /// 流体中按跳跃上浮的竖直推力（施加于阻力之后以保证岩浆/水中净上浮为正）。
    ///
    /// Buoyant upward impulse when holding jump inside fluids.
    pub liquid_buoyancy: f32,
    /// 单 tick 单轴位移上限（防御性；覆盖疾飞与击退）。
    ///
    /// Per-axis displacement cap per tick.
    pub max_displacement: f32,
}

impl Default for MoveTuning {
    fn default() -> Self {
        Self {
            gravity: 0.08,
            air_drag: 0.98,
            horizontal_air_drag: 0.91,
            ground_friction: 0.6 * 0.91,
            walk_accel: 0.1,
            sprint_multiplier: 1.3,
            sneak_multiplier: 0.3,
            air_accel: 0.02,
            fly_accel: 0.12,
            fly_drag: 0.8,
            jump_velocity: 0.42,
            fly_vertical_speed: 0.42,
            terminal_velocity: 3.92,
            step_height: 0.6,
            climb_speed: 0.2,
            liquid_gravity: 0.02,
            liquid_buoyancy: 0.06,
            max_displacement: 1.6,
        }
    }
}

/// 由方块稠密快照采样的单 tick 局部物理环境（纯数据，不持世界锁）。
///
/// Per-tick local physical environment sampled from compiled block columns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveEnv {
    /// 脚下方块表面滑度（`minecraft:friction`，`None` 按默认 0.6 处理）。
    pub surface_friction: Option<f32>,
    /// 脚下/体表方块速度乘子（来自 `sc:movement_modifier`，默认 1.0）。
    pub speed_multiplier: f32,
    /// 落地竖直反弹系数（来自 `sc:movement_modifier`，如史莱姆块 0.8）。
    pub bounciness: f32,
    /// 是否抑制跳跃（如蜂蜜块）。
    pub blocks_jump: bool,
    /// 是否位于可攀爬方块内（`sc:movement_modifier.climbable`）。
    pub on_climbable: bool,
    /// 是否处于流体中（水/熔岩）。
    pub in_liquid: bool,
    /// 流体阻尼系数（水 0.8，熔岩 0.5，非流体 1.0）。
    pub liquid_drag: f32,
    /// 流体被动推力向量（每 tick 位移增量）。
    pub liquid_flow: (f32, f32, f32),
    /// 当前是否处于水平游泳姿态。
    pub swimming: bool,
}

impl Default for MoveEnv {
    fn default() -> Self {
        Self {
            surface_friction: None,
            speed_multiplier: 1.0,
            bounciness: 0.0,
            blocks_jump: false,
            on_climbable: false,
            in_liquid: false,
            liquid_drag: 1.0,
            liquid_flow: (0.0, 0.0, 0.0),
            swimming: false,
        }
    }
}

/// 权威运动状态（脚部坐标 + 速度 + 着地）。
///
/// Authoritative motion state (feet position + velocity + grounded).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct MoveState {
    /// 脚部坐标（与 `MoveEntityAbsolute` 同一基准）。
    ///
    /// Feet position (same basis as `MoveEntityAbsolute`).
    pub position: Position,
    /// 速度（每 tick 的位移）。
    ///
    /// Velocity (displacement per tick).
    pub velocity: Velocity,
    /// 是否着地。
    ///
    /// Whether the entity is grounded.
    pub on_ground: bool,
}

/// 单 tick 的移动意愿（由 `PlayerAuthInput` 归一化而来）。
///
/// One tick of movement intent (normalised from `PlayerAuthInput`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveCommand {
    /// 本地横向输入（右为正）。
    ///
    /// Local strafe input (right is positive).
    pub move_x: f32,
    /// 本地前后输入（前为正）。
    ///
    /// Local forward input (forward is positive).
    pub move_z: f32,
    /// 朝向（度，0 = +Z）。
    ///
    /// Yaw in degrees (0 = +Z).
    pub yaw: f32,
    /// 是否按住跳跃。
    ///
    /// Whether jump is held.
    pub jumping: bool,
    /// 是否潜行。
    ///
    /// Whether sneaking.
    pub sneaking: bool,
    /// 是否疾跑。
    ///
    /// Whether sprinting.
    pub sprinting: bool,
    /// 是否飞行。
    ///
    /// Whether flying.
    pub flying: bool,
}

impl Default for MoveCommand {
    fn default() -> Self {
        Self {
            move_x: 0.0,
            move_z: 0.0,
            yaw: 0.0,
            jumping: false,
            sneaking: false,
            sprinting: false,
            flying: false,
        }
    }
}

impl MoveCommand {
    /// 构造一条移动意愿。
    ///
    /// Builds one movement intent.
    ///
    /// - `move_x` / `move_z`: 本地输入向量
    /// - `yaw`: 朝向（度）
    /// - `jumping` / `sneaking` / `sprinting` / `flying`: 姿态标志
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        move_x: f32,
        move_z: f32,
        yaw: f32,
        jumping: bool,
        sneaking: bool,
        sprinting: bool,
        flying: bool,
    ) -> Self {
        Self {
            move_x,
            move_z,
            yaw,
            jumping,
            sneaking,
            sprinting,
            flying,
        }
    }
}

/// 把本地输入向量按朝向旋转到世界坐标，并归一化到长度 `<= 1`。
///
/// Rotates the local input vector into world space by yaw and normalises it to
/// length `<= 1` (diagonal movement must not exceed the axis speed).
///
/// - `cmd`: 移动意愿
#[inline]
pub fn wish_direction(cmd: &MoveCommand) -> (f32, f32) {
    let (sin_yaw, cos_yaw) = cmd.yaw.to_radians().sin_cos();
    // Bedrock 约定：yaw 0 面向 +Z（南），Forward = (-sin, cos)，
    // PlayerAuthInput.move_vector_x 为 +1=右(D) / -1=左(A)，Right = (-cos, -sin)。
    let world_x = -cmd.move_x * cos_yaw - cmd.move_z * sin_yaw;
    let world_z = cmd.move_z * cos_yaw - cmd.move_x * sin_yaw;
    let len_sq = world_x * world_x + world_z * world_z;
    if len_sq > 1.0 {
        let len = len_sq.sqrt();
        (world_x / len, world_z / len)
    } else {
        (world_x, world_z)
    }
}

/// 推演一步（默认环境参数，保持向后兼容）。
///
/// Simulates one tick with default environment properties.
pub fn simulate(
    previous: &MoveState,
    cmd: &MoveCommand,
    tuning: &MoveTuning,
    aabb: &Aabb,
    collides: impl Fn(&Aabb) -> bool,
) -> MoveState {
    simulate_with_env(previous, cmd, tuning, &MoveEnv::default(), aabb, collides)
}

/// 基于数据驱动环境参数推演一步。碰撞探测由 `collides` 注入。
///
/// Simulates one tick using compiled block-environment modifiers.
pub fn simulate_with_env(
    previous: &MoveState,
    cmd: &MoveCommand,
    tuning: &MoveTuning,
    env: &MoveEnv,
    aabb: &Aabb,
    collides: impl Fn(&Aabb) -> bool,
) -> MoveState {
    let mut position = previous.position;
    let mut velocity = previous.velocity;
    let mut on_ground = previous.on_ground;

    let (wish_x, wish_z) = wish_direction(cmd);

    // 1. 水平加速度（飞行 / 流体 / 地面 / 空中；顺序对齐原版：先加速再位移，最后施加摩擦阻力）。
    let mut accel = if cmd.flying {
        let fly_sprint = if cmd.sprinting { 2.0 } else { 1.0 };
        tuning.fly_accel * fly_sprint
    } else if env.in_liquid {
        let mut base = if env.swimming {
            tuning.air_accel * 1.5
        } else {
            tuning.air_accel
        };
        if cmd.sprinting {
            base *= tuning.sprint_multiplier;
        }
        base
    } else if on_ground {
        let friction_scale = match env.surface_friction {
            Some(f) => (0.6 / f.clamp(0.05, 0.99)).powi(3).clamp(0.15, 2.5),
            None => 1.0,
        };
        tuning.walk_accel * friction_scale
    } else {
        tuning.air_accel
    };
    if !cmd.flying && !env.in_liquid && cmd.sprinting {
        accel *= tuning.sprint_multiplier;
    }
    if cmd.sneaking {
        accel *= tuning.sneak_multiplier;
    }
    accel *= env.speed_multiplier.clamp(0.0, 2.0);
    velocity.x += wish_x * accel;
    velocity.z += wish_z * accel;

    if env.in_liquid && !cmd.flying {
        velocity.x += env.liquid_flow.0.clamp(-0.15, 0.15);
        velocity.y += env.liquid_flow.1.clamp(-0.15, 0.15);
        velocity.z += env.liquid_flow.2.clamp(-0.15, 0.15);
    }

    // 2. 竖直：飞行 / 跳跃（含疾跑起跳水平冲量）/ 攀爬。
    if cmd.flying {
        velocity.y = if cmd.jumping {
            tuning.fly_vertical_speed
        } else if cmd.sneaking {
            -tuning.fly_vertical_speed
        } else {
            0.0
        };
        on_ground = false;
    } else if env.on_climbable && !env.in_liquid {
        if cmd.jumping {
            velocity.y = tuning.climb_speed;
        } else if cmd.sneaking {
            velocity.y = 0.0;
        } else if velocity.y < -0.15 {
            velocity.y = -0.15;
        }
    } else if !env.in_liquid && cmd.jumping && on_ground && !env.blocks_jump {
        velocity.y = tuning.jump_velocity;
        on_ground = false;
        if cmd.sprinting {
            let (sin_yaw, cos_yaw) = cmd.yaw.to_radians().sin_cos();
            velocity.x += -sin_yaw * 0.2;
            velocity.z += cos_yaw * 0.2;
        }
    }

    // 3. 单轴位移上限（防御性）。
    let cap = tuning.max_displacement;
    velocity.x = velocity.x.clamp(-cap, cap);
    velocity.z = velocity.z.clamp(-cap, cap);

    // 4. 分轴扫掠：先竖直（落地/反弹/顶头），再水平（潜行防坠 + 撞墙 + 台阶迈步）。
    if velocity.y != 0.0 {
        let probe = aabb.at(position.x, position.y + velocity.y, position.z);
        if collides(&probe) {
            let impact_vy = velocity.y;
            if impact_vy < 0.0 {
                let bounce_vy = -impact_vy * env.bounciness.clamp(0.0, 2.0);
                if !cmd.flying && !cmd.sneaking && env.bounciness > 0.0 && bounce_vy > 0.05 {
                    velocity.y = bounce_vy.min(tuning.terminal_velocity);
                    on_ground = false;
                } else {
                    on_ground = true;
                    velocity.y = 0.0;
                }
            } else {
                velocity.y = 0.0;
            }
        } else {
            position.y += velocity.y;
            if velocity.y < 0.0 {
                on_ground = false;
            }
        }
    } else if !cmd.flying {
        // 静止时也探测脚下：站着不动也要维持 `on_ground`。
        let below = aabb.at(position.x, position.y - 0.02, position.z);
        on_ground = collides(&below);
    }

    let sneak_edge_clamp = cmd.sneaking
        && on_ground
        && !cmd.flying
        && !env.in_liquid
        && !env.on_climbable
        && collides(&aabb.at(position.x, position.y - 0.55, position.z));

    let move_axis = |position: &mut Position, velocity: &mut Velocity, axis: u8| {
        let delta = if axis == 0 { velocity.x } else { velocity.z };
        if delta == 0.0 {
            return;
        }
        let (px, pz) = if axis == 0 {
            (position.x + delta, position.z)
        } else {
            (position.x, position.z + delta)
        };
        if sneak_edge_clamp && !collides(&aabb.at(px, position.y - 0.55, pz)) {
            if axis == 0 {
                velocity.x = 0.0;
            } else {
                velocity.z = 0.0;
            }
            return;
        }
        if !collides(&aabb.at(px, position.y, pz)) {
            if axis == 0 {
                position.x = px;
            } else {
                position.z = pz;
            }
            return;
        }
        // 台阶迈步：着地时抬升 `step_height` 再试一次（楼梯/半砖），并向下贴合到台阶顶面。
        if on_ground && tuning.step_height > 0.0 {
            let raised = position.y + tuning.step_height;
            if !collides(&aabb.at(px, raised, pz))
                && !collides(&aabb.at(position.x, raised, position.z))
            {
                let mut lo = position.y;
                let mut hi = raised;
                for _ in 0..5 {
                    let mid = 0.5 * (lo + hi);
                    if collides(&aabb.at(px, mid, pz)) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                position.y = hi;
                if axis == 0 {
                    position.x = px;
                } else {
                    position.z = pz;
                }
                return;
            }
        }
        if axis == 0 {
            velocity.x = 0.0;
        } else {
            velocity.z = 0.0;
        }
    };
    move_axis(&mut position, &mut velocity, 0);
    move_axis(&mut position, &mut velocity, 1);

    // 5. 位移后施加水平摩擦/流体阻尼与重力（对齐 Bedrock/Java travel() 顺序）。
    let h_drag = if cmd.flying {
        tuning.fly_drag
    } else if env.in_liquid {
        env.liquid_drag.clamp(0.1, 0.99)
    } else if on_ground {
        env.surface_friction
            .map_or(tuning.ground_friction, |f| f.clamp(0.0, 0.99) * 0.91)
    } else {
        tuning.horizontal_air_drag
    };
    velocity.x *= h_drag;
    velocity.z *= h_drag;

    if !cmd.flying && !env.on_climbable {
        if env.in_liquid {
            let v_drag = env.liquid_drag.clamp(0.1, 0.99);
            velocity.y = velocity.y * v_drag - tuning.liquid_gravity;
            if cmd.jumping {
                // 浮力加在阻力之后：水(0.8)和岩浆(0.5)按跳跃都能产生正的净上浮速度，不再被 0.5*0.04-0.02=0 抵消。
                velocity.y = (velocity.y + tuning.liquid_buoyancy).min(0.28);
                on_ground = false;
            }
        } else {
            velocity.y = (velocity.y - tuning.gravity) * tuning.air_drag;
        }
        if velocity.y < -tuning.terminal_velocity {
            velocity.y = -tuning.terminal_velocity;
        }
    }

    MoveState {
        position,
        velocity,
        on_ground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed() -> Aabb {
        Aabb::from_size(0.3, 1.8)
    }

    /// 地面在 `y = 0`（脚下），`x >= 2` 处有一堵墙。
    fn world(aabb: &Aabb) -> bool {
        aabb.min_y <= 0.0 || aabb.min_x >= 2.0
    }

    #[test]
    fn falling_lands_and_stops() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 3.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        for _ in 0..40 {
            state = simulate(&state, &MoveCommand::default(), &tuning, &aabb, |probe| {
                world(probe)
            });
        }
        assert!(state.on_ground, "落地后必须置 on_ground");
        // 静止时每 tick 仍会被重力压向地面再被碰撞清零，所以竖直速度是
        // "上一 tick 的重力残留"（原版同样如此），只要求它贴着 0 且不向上。
        assert!(
            state.velocity.y <= 0.0 && state.velocity.y.abs() < 0.1,
            "落地后竖直速度应贴近 0，实际 {}",
            state.velocity.y
        );
        assert!(state.position.y >= 0.0 && state.position.y < 0.5, "落点贴近地面");
    }

    #[test]
    fn walking_forward_moves_along_plus_z_and_is_capped() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 0.0, 0.0),
            velocity: Velocity::default(),
            on_ground: true,
        };
        let cmd = MoveCommand::new(0.0, 1.0, 0.0, false, false, false, false);
        for _ in 0..20 {
            state = simulate(&state, &cmd, &tuning, &aabb, |probe| world(probe));
        }
        assert!(state.position.z > 1.0, "持续前进必须产生位移");
        assert!(
            state.velocity.z < 0.3,
            "步行速度应稳定在约 0.2 格/tick，实际 {}",
            state.velocity.z
        );
        assert_eq!(state.position.x, 0.0, "直行不应有横向漂移");
    }

    #[test]
    fn jump_leaves_ground_then_returns() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 0.0, 0.0),
            velocity: Velocity::default(),
            on_ground: true,
        };
        let jump = MoveCommand::new(0.0, 0.0, 0.0, true, false, false, false);
        state = simulate(&state, &jump, &tuning, &aabb, |probe| world(probe));
        assert!(state.velocity.y > 0.0, "起跳必须产生向上速度");
        assert!(!state.on_ground);

        let idle = MoveCommand::default();
        let mut max_y = state.position.y;
        for _ in 0..40 {
            state = simulate(&state, &idle, &tuning, &aabb, |probe| world(probe));
            max_y = max_y.max(state.position.y);
        }
        assert!(max_y > 1.0, "标准起跳高度应超过 1 格，实际 {max_y}");
        assert!(state.on_ground, "最终必须落回地面");
    }

    #[test]
    fn wall_stops_horizontal_movement() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(1.5, 0.0, 0.0),
            velocity: Velocity::default(),
            on_ground: true,
        };
        let cmd = MoveCommand::new(0.0, 1.0, 90.0, false, false, false, false); // 面向 +X
        for _ in 0..40 {
            state = simulate(&state, &cmd, &tuning, &aabb, |probe| world(probe));
        }
        assert!(state.position.x < 2.0, "墙必须挡住水平移动，实际 {}", state.position.x);
    }

    #[test]
    fn diagonal_input_is_normalised() {
        let cmd = MoveCommand::new(1.0, 1.0, 0.0, false, false, false, false);
        let (x, z) = wish_direction(&cmd);
        let len = (x * x + z * z).sqrt();
        assert!((len - 1.0).abs() < 1e-5, "斜向输入必须归一化，实际 {len}");
    }

    #[test]
    fn flying_ignores_gravity() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 10.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        let cmd = MoveCommand::new(0.0, 0.0, 0.0, false, false, false, true);
        for _ in 0..20 {
            state = simulate(&state, &cmd, &tuning, &aabb, |_| false);
        }
        assert_eq!(state.position.y, 10.0, "飞行模式不受重力影响");
    }

    #[test]
    fn sneak_prevents_falling_off_ledge() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 0.0, 0.7),
            velocity: Velocity::default(),
            on_ground: true,
        };
        // Platform only covers z <= 1.0.
        let platform = |p: &Aabb| p.min_y <= 0.0 && p.min_z <= 1.0;
        let cmd = MoveCommand::new(0.0, 1.0, 0.0, false, true, false, false);
        for _ in 0..30 {
            state = simulate(&state, &cmd, &tuning, &aabb, platform);
        }
        assert!(
            state.position.z <= 1.35,
            "sneaking must clamp at ledge instead of walking off into air, z={}",
            state.position.z
        );
        assert!(state.on_ground, "player must remain supported at ledge");
    }

    #[test]
    fn sub_block_slab_step_up() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 0.0, 0.0),
            velocity: Velocity::default(),
            on_ground: true,
        };
        // Ground at y<=0, slab at z>=1.0 with top y=0.5.
        let slab_world = |p: &Aabb| p.min_y <= 0.0 || (p.max_z > 1.0 && p.min_y < 0.5);
        let cmd = MoveCommand::new(0.0, 1.0, 0.0, false, false, false, false);
        for _ in 0..25 {
            state = simulate(&state, &cmd, &tuning, &aabb, slab_world);
        }
        assert!(
            state.position.z > 1.0 && state.position.y >= 0.45 && state.position.y <= 0.65,
            "player must step smoothly onto 0.5 slab, pos={:?}",
            state.position
        );
    }

    #[test]
    fn climbable_allows_vertical_ascent_and_sneak_hold() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let env = MoveEnv {
            on_climbable: true,
            ..Default::default()
        };
        let mut state = MoveState {
            position: Position::new(0.0, 1.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        let climb = MoveCommand::new(0.0, 0.0, 0.0, true, false, false, false);
        for _ in 0..5 {
            state = simulate_with_env(&state, &climb, &tuning, &env, &aabb, |_| false);
        }
        assert!(state.position.y > 1.5, "climbing with jump must ascend");

        let y_before_hold = state.position.y;
        let hold = MoveCommand::new(0.0, 0.0, 0.0, false, true, false, false);
        for _ in 0..5 {
            state = simulate_with_env(&state, &hold, &tuning, &env, &aabb, |_| false);
        }
        assert!(
            (state.position.y - y_before_hold).abs() < 1e-4,
            "sneaking on ladder must hold vertical position"
        );
    }

    #[test]
    fn friction_bounciness_and_fluid_modifiers_behave_as_configured() {
        let tuning = MoveTuning::default();
        let aabb = boxed();

        // 1. Honey slow + jump suppression.
        let honey_env = MoveEnv {
            speed_multiplier: 0.4,
            blocks_jump: true,
            ..Default::default()
        };
        let jump_on_honey = simulate_with_env(
            &MoveState {
                position: Position::new(0.0, 0.0, 0.0),
                velocity: Velocity::default(),
                on_ground: true,
            },
            &MoveCommand::new(0.0, 0.0, 0.0, true, false, false, false),
            &tuning,
            &honey_env,
            &aabb,
            |p| p.min_y <= 0.0,
        );
        assert!(jump_on_honey.velocity.y <= 0.0, "blocks_jump must suppress jump");

        // 2. Slime bounce when not sneaking.
        let bounce_env = MoveEnv {
            bounciness: 0.8,
            ..Default::default()
        };
        let bounced = simulate_with_env(
            &MoveState {
                position: Position::new(0.0, 0.2, 0.0),
                velocity: Velocity::new(0.0, -0.5, 0.0),
                on_ground: false,
            },
            &MoveCommand::default(),
            &tuning,
            &bounce_env,
            &aabb,
            |p| p.min_y <= 0.0,
        );
        assert!(bounced.velocity.y > 0.2, "slime must bounce vertical velocity");

        // 3. Water buoyancy when jumping.
        let water_env = MoveEnv {
            in_liquid: true,
            liquid_drag: 0.8,
            ..Default::default()
        };
        let mut wet = MoveState {
            position: Position::new(0.0, 5.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        let swim_up = MoveCommand::new(0.0, 0.0, 0.0, true, false, false, false);
        for _ in 0..10 {
            wet = simulate_with_env(&wet, &swim_up, &tuning, &water_env, &aabb, |_| false);
        }
        assert!(wet.position.y > 5.0, "jumping in water must float upward");
    }

    #[test]
    fn strafe_right_moves_west_when_facing_south() {
        let cmd_right = MoveCommand::new(1.0, 0.0, 0.0, false, false, false, false);
        let (wx, wz) = wish_direction(&cmd_right);
        assert!(wx < -0.99 && wz.abs() < 1e-5, "D (+1) facing +Z must strafe West (-X), got ({wx}, {wz})");

        let cmd_left = MoveCommand::new(-1.0, 0.0, 0.0, false, false, false, false);
        let (lx, lz) = wish_direction(&cmd_left);
        assert!(lx > 0.99 && lz.abs() < 1e-5, "A (-1) facing +Z must strafe East (+X), got ({lx}, {lz})");
    }

    #[test]
    fn creative_flying_matches_vanilla_horizontal_and_vertical_speed() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let mut state = MoveState {
            position: Position::new(0.0, 20.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        let cmd = MoveCommand::new(0.0, 1.0, 0.0, true, false, true, true);
        for _ in 0..10 {
            state = simulate(&state, &cmd, &tuning, &aabb, |_| false);
        }
        assert!(
            state.position.y > 24.0,
            "creative flying upward must ascend near 0.42/tick, y={}",
            state.position.y
        );
        assert!(
            state.position.z > 5.0,
            "sprint flying forward must cover >0.5 blocks/tick without clamping to walk speed, z={}",
            state.position.z
        );
    }

    #[test]
    fn lava_swimming_produces_net_upward_buoyancy() {
        let tuning = MoveTuning::default();
        let aabb = boxed();
        let lava_env = MoveEnv {
            in_liquid: true,
            liquid_drag: 0.5,
            ..Default::default()
        };
        let mut state = MoveState {
            position: Position::new(0.0, 10.0, 0.0),
            velocity: Velocity::default(),
            on_ground: false,
        };
        let swim_up = MoveCommand::new(0.0, 1.0, 0.0, true, false, false, false);
        for _ in 0..15 {
            state = simulate_with_env(&state, &swim_up, &tuning, &lava_env, &aabb, |_| false);
        }
        assert!(
            state.position.y > 10.3,
            "holding jump in lava must float upward instead of stalling at 0, y={}",
            state.position.y
        );
        assert!(state.position.z > 0.2, "forward swim in lava must advance");
    }
}
