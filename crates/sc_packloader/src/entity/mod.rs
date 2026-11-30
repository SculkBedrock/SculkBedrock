//! 实体定义与生成：实体描述、组件容器与实体生成器。
//!
//! Entity definitions and spawning: entity descriptions, the component
//! container, and the entity spawner.

pub mod behavior_component;
pub mod builtin_event;
pub mod classification;
pub mod component;
pub mod property;

use crate::components_export;
use crate::entity::behavior_component::*;
use crate::entity::classification::MobTags;
use crate::entity::component::*;
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt::{Debug, Formatter};

/// 实体组件：实体的基础身份信息。
///
/// Entity component: the basic identity information of an entity.
#[derive(Component, Debug)]
pub struct MinecraftEntity {
    /// 资源格式版本号。
    ///
    /// Resource format version.
    pub format_version: String,
    /// 实体描述（标识符、生成类别等）。
    ///
    /// Entity description (identifier, spawn category, etc.).
    pub description: Option<MinecraftEntityDescription>,
}

/// 实体描述：标识符与可生成/可召唤等标记。
///
/// Entity description: the identifier along with spawnable/summonable flags.
#[derive(Deserialize, Debug, Clone)]
pub struct MinecraftEntityDescription {
    /// 实体标识名（如 `minecraft:zombie`）。
    ///
    /// Entity identifier name (e.g. `minecraft:zombie`).
    pub identifier: String,
    /// 运行时标识符（供网络层使用）。
    ///
    /// Runtime identifier (used by the networking layer).
    pub runtime_identifier: Option<String>,
    /// 生成类别（如 `monster`）。
    ///
    /// Spawn category (e.g. `monster`).
    pub spawn_category: Option<String>,
    /// 是否允许通过刷怪蛋生成。
    ///
    /// Whether the entity can be spawned from a spawn egg.
    #[serde(default)]
    pub is_spawnable: bool,
    /// 是否允许通过召唤生成。
    ///
    /// Whether the entity can be summoned.
    #[serde(default)]
    pub is_summonable: bool,
    /// 是否为实验性实体。
    ///
    /// Whether the entity is experimental.
    #[serde(default)]
    pub is_experimental: bool,
}

/// 实体生成器：描述文件中的实体定义及其组件集合。
///
/// Entity spawner: the entity definition in a description file together with
/// its component set.
#[derive(Deserialize, Clone)]
pub struct MinecraftEntitySpawner {
    /// 资源格式版本号（反序列化时跳过，由上层回填）。
    ///
    /// Resource format version (skipped while deserializing; backfilled by
    /// the caller).
    #[serde(skip_deserializing)]
    pub format_version: String,
    /// 实体描述。
    ///
    /// Entity description.
    pub description: Option<MinecraftEntityDescription>,
    /// 实体组件集合。
    ///
    /// The entity component set.
    pub components: Option<EntityComponents>,
    /// 组件组：按名称保存的可复用组件集合。
    ///
    /// Component groups: named reusable component sets.
    pub component_groups: Option<Map<String, Value>>,
    /// 生物/敌对/无生命分类（加载期由 `type_family` 算出，运行期只读）。
    ///
    /// Mob/hostile/inanimate classification (computed at load from `type_family`,
    /// read-only at runtime).
    #[serde(skip)]
    pub mob_tags: MobTags,
}

/// 生物标记：该实体是生物（`mob ∪ animal ∪ fish` 家族，或 `monster` 蕴含），
/// 由版本包 tag 在加载期算出，服务端从不按名字或血量推断。
///
/// Mob marker: a creature by the pack's own family tags; never inferred from the
/// identifier or from health.
///
/// 语义：参与可见集、挂权威生命值、死亡后走移除路径（`docs/entity_visibility_and_health_design_2026-10-25.md` §3.3）。
/// Semantics: joins the viewer sets, receives authoritative health, and takes the
/// removal path on death.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MinecraftMob;

/// 敌对生物标记：`type_family` 含 `monster`。
///
/// Hostile marker: the pack declares the `monster` family.
///
/// **必须与 [`MinecraftMob`] 一起使用**：`mob && monster` 才是“敌对生物”，
/// 单看任一都不完整（数据里 `monster` 会蕴含 `MinecraftMob`，见 [`MobTags::resolve`]）。
/// **Always use it together with [`MinecraftMob`]**: only `mob && monster` means a
/// hostile creature.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MinecraftMonster;

/// 否决标记：版本包同时声明了 `mob` 与 `inanimate`（本包为盔甲架与三脚架）。
///
/// Veto marker: the pack claims both `mob` and `inanimate`.
///
/// 挂本标记的实体**不会**挂 [`MinecraftMob`]：无生命实体不能因为写了 `mob` 就
/// 参与生命值/坠落死亡/可见集。它把“包数据自相矛盾”变成可观察状态
/// （加载期 `warn` + 运行时诊断），而不是靠注释解释。
/// Such an entity never receives [`MinecraftMob`]: an inanimate object must not gain
/// health, fall damage or viewer management just because the pack also wrote `mob`.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MinecraftMobInanimate;

impl MinecraftEntitySpawner {
    /// 在世界中生成实体，并挂载其组件。
    ///
    /// Spawns the entity in the world and attaches its components.
    ///
    /// - `world`: 目标世界
    ///
    /// # Returns
    /// 新实体的实体 id。
    pub fn spawn(&self, world: &World) -> EntityId {
        let entity = world.spawn(MinecraftEntity {
            format_version: self.format_version.clone(),
            description: self.description.clone(),
        });
        if let Some(components) = self.components.clone() {
            components.insert(world, &entity);
        }
        self.attach_classification(world, &entity);
        entity
    }

    /// 将实体身份与组件挂载到已存在的实体上。
    ///
    /// Attaches the entity identity and components to an existing entity.
    ///
    /// - `world`: 目标世界
    /// - `entity`: 目标实体 id
    pub fn insert(&self, world: &World, entity: &EntityId) {
        world.add_component(
            entity,
            MinecraftEntity {
                format_version: self.format_version.clone(),
                description: self.description.clone(),
            },
        );
        if let Some(components) = self.components.clone() {
            components.insert(world, entity);
        }
        self.attach_classification(world, entity);
    }

    /// 按加载期分类挂上生物/敌对/否决标记（三个标记互斥关系已由 [`MobTags::resolve`] 保证）。
    ///
    /// Attaches the mob/hostile/veto markers from the load-time classification
    /// (mutual exclusion is guaranteed by [`MobTags::resolve`]).
    ///
    /// - `world`: 目标世界
    /// - `entity`: 目标实体 id
    fn attach_classification(&self, world: &World, entity: &EntityId) {
        if self.mob_tags.is_mob {
            world.add_component(entity, MinecraftMob);
        }
        if self.mob_tags.is_monster {
            world.add_component(entity, MinecraftMonster);
        }
        if self.mob_tags.is_mob_inanimate {
            world.add_component(entity, MinecraftMobInanimate);
        }
    }

    /// 该实体是否生物（分类结果）。
    ///
    /// Whether the entity is a creature.
    pub fn is_mob(&self) -> bool {
        self.mob_tags.is_mob
    }

    /// 该实体是否敌对生物。
    ///
    /// Whether the entity is a hostile creature.
    pub fn is_monster(&self) -> bool {
        self.mob_tags.is_monster
    }
}

impl Debug for MinecraftEntitySpawner {
    /// 调试输出：打印描述、组件与解析后的组件组。
    ///
    /// Debug output: prints the description, the components, and the parsed
    /// component groups.
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        // Convert the component_groups Value into Vec<EntityComponents>
        let mut f = f.debug_struct("MinecraftEntity");
        f.field("format_version", &self.format_version)
            .field("description", &self.description);
        if let Some(component_groups) = self.component_groups.as_ref() {
            let x = component_groups
                .iter()
                .filter_map(|(key, v)| {
                    serde_json::from_value::<EntityComponents>(v.clone())
                        .ok()
                        .map(|value| (key.clone(), value))
                })
                .collect::<HashMap<String, EntityComponents>>();
            f.field("component_groups", &x);
        }
        f.field("components", &self.components).finish()
    }
}

components_export![
    EntityComponents,
    AddRider = "minecraft:addrider",
    AdmireItem = "minecraft:admire_item",
    Ageable = "minecraft:ageable",
    AmbientSoundInterval = "minecraft:ambient_sound_interval",
    AngerLevel = "minecraft:anger_level",
    Angry = "minecraft:angry",
    AnnotationBreakDoor = "minecraft:annotation_break_door",
    AnnotationOpenDoor = "minecraft:annotation_open_door",
    AreaAttack = "minecraft:area_attack",
    Attack = "minecraft:attack",
    AttackCooldown = "minecraft:attack_cooldown",
    AttackDamage = "minecraft:attack_damage",
    Balloonable = "minecraft:balloonable",
    Barter = "minecraft:barter",
    BlockClimber = "minecraft:block_climber",
    BlockSensor = "minecraft:block_sensor",
    BodyRotationBlocked = "minecraft:body_rotation_blocked",
    Boostable = "minecraft:boostable",
    Boss = "minecraft:boss",
    BreakBlocks = "minecraft:break_blocks",
    Breathable = "minecraft:breathable",
    Breedable = "minecraft:breedable",
    Bribeable = "minecraft:bribeable",
    Buoyant = "minecraft:buoyant",
    BurnsInDaylight = "minecraft:burns_in_daylight",
    CanClimb = "minecraft:can_climb",
    CanFly = "minecraft:can_fly",
    CanJoinRaid = "minecraft:can_join_raid",
    CanPowerJump = "minecraft:can_power_jump",
    CelebrateHunt = "minecraft:celebrate_hunt",
    CollisionBox = "minecraft:collision_box",
    Color = "minecraft:color",
    Color2 = "minecraft:color2",
    CombatRegeneration = "minecraft:combat_regeneration",
    ConditionalBandwidthOptimization = "minecraft:conditional_bandwidth_optimization",
    CustomHitTest = "minecraft:custom_hit_test",
    DamageOverTime = "minecraft:damage_over_time",
    DamageSensor = "minecraft:damage_sensor",
    Dash = "minecraft:dash",
    DefaultLookAngle = "minecraft:default_look_angle",
    Despawn = "minecraft:despawn",
    DryingOutTimer = "minecraft:drying_out_timer",
    Dweller = "minecraft:dweller",
    EconomyTradeTable = "minecraft:economy_trade_table",
    EntitySensor = "minecraft:entity_sensor",
    EnvironmentSensor = "minecraft:environment_sensor",
    EquipItem = "minecraft:equip_item",
    Equipment = "minecraft:equipment",
    Equippable = "minecraft:equippable",
    ExhaustionValues = "minecraft:exhaustion_values",
    ExperienceReward = "minecraft:experience_reward",
    Explode = "minecraft:explode",
    FireImmune = "minecraft:fire_immune",
    FloatsInLiquid = "minecraft:floats_in_liquid",
    Flocking = "minecraft:flocking",
    FlyingSpeed = "minecraft:flying_speed",
    FollowRange = "minecraft:follow_range",
    FrictionModifier = "minecraft:friction_modifier",
    GameEventMovementTracking = "minecraft:game_event_movement_tracking",
    Genetics = "minecraft:genetics",
    Giveable = "minecraft:giveable",
    GroundOffset = "minecraft:ground_offset",
    GroupSize = "minecraft:group_size",
    GrowsCrop = "minecraft:grows_crop",
    Healable = "minecraft:healable",
    Health = "minecraft:health",
    Heartbeat = "minecraft:heartbeat",
    Hide = "minecraft:hide",
    Home = "minecraft:home",
    HorseJumpStrength = "minecraft:horse.jump_strength",
    HurtOnCondition = "minecraft:hurt_on_condition",
    InputGroundControlled = "minecraft:input_ground_controlled",
    InsideBlockNotifier = "minecraft:inside_block_notifier",
    Insomnia = "minecraft:insomnia",
    InstantDespawn = "minecraft:instant_despawn",
    Interact = "minecraft:interact",
    Inventory = "minecraft:inventory",
    IsBaby = "minecraft:is_baby",
    IsCharged = "minecraft:is_charged",
    IsChested = "minecraft:is_chested",
    IsDyeable = "minecraft:is_dyeable",
    IsHiddenWhenInvisible = "minecraft:is_hidden_when_invisible",
    IsIgnited = "minecraft:is_ignited",
    IsIllagerCaptain = "minecraft:is_illager_captain",
    IsSaddled = "minecraft:is_saddled",
    IsShaking = "minecraft:is_shaking",
    IsSheared = "minecraft:is_sheared",
    IsStackable = "minecraft:is_stackable",
    IsStunned = "minecraft:is_stunned",
    IsTamed = "minecraft:is_tamed",
    ItemControllable = "minecraft:item_controllable",
    ItemHopper = "minecraft:item_hopper",
    JumpDynamic = "minecraft:jump.dynamic",
    JumpStatic = "minecraft:jump.static",
    KnockbackResistance = "minecraft:knockback_resistance",
    LavaMovement = "minecraft:lava_movement",
    Leashable = "minecraft:leashable",
    LookAt = "minecraft:lookat",
    Loot = "minecraft:loot",
    ManagedWanderingTrader = "minecraft:managed_wandering_trader",
    MarkVariant = "minecraft:mark_variant",
    MobEffect = "minecraft:mob_effect",
    MovementAmphibious = "minecraft:movement.amphibious",
    MovementBasic = "minecraft:movement.basic",
    MovementDolphin = "minecraft:movement.dolphin",
    MovementFly = "minecraft:movement.fly",
    MovementGeneric = "minecraft:movement.generic",
    MovementGlide = "minecraft:movement.glide",
    MovementHover = "minecraft:movement.hover",
    MovementJump = "minecraft:movement.jump",
    MovementSkip = "minecraft:movement.skip",
    MovementSoundDistanceOffset = "minecraft:movement_sound_distance_offset",
    MovementSway = "minecraft:movement.sway",
    Nameable = "minecraft:nameable",
    NavigationClimb = "minecraft:navigation.climb",
    NavigationFloat = "minecraft:navigation.float",
    NavigationFly = "minecraft:navigation.fly",
    NavigationGeneric = "minecraft:navigation.generic",
    NavigationHover = "minecraft:navigation.hover",
    NavigationSwim = "minecraft:navigation.swim",
    NavigationWalk = "minecraft:navigation.walk",
    OutOfControl = "minecraft:out_of_control",
    Peek = "minecraft:peek",
    Persistent = "minecraft:persistent",
    Physics = "minecraft:physics",
    PlayerExhaustion = "minecraft:player.exhaustion",
    PlayerExperience = "minecraft:player.experience",
    PlayerLevel = "minecraft:player.level",
    PlayerSaturation = "minecraft:player.saturation",
    PreferredPath = "minecraft:preferred_path",
    Projectile = "minecraft:projectile",
    PushThrough = "minecraft:push_through",
    Pushable = "minecraft:pushable",
    RaidTrigger = "minecraft:raid_trigger",
    RailMovement = "minecraft:rail_movement",
    RailSensor = "minecraft:rail_sensor",
    RavagerBlocked = "minecraft:ravager_blocked",
    Rideable = "minecraft:rideable",
    ScaffoldingClimber = "minecraft:scaffolding_climber",
    Scale = "minecraft:scale",
    ScaleByAge = "minecraft:scale_by_age",
    Scheduler = "minecraft:scheduler",
    Shareables = "minecraft:shareables",
    Shooter = "minecraft:shooter",
    Sittable = "minecraft:sittable",
    SkinId = "minecraft:skin_id",
    SoundVolume = "minecraft:sound_volume",
    SpawnEntity = "minecraft:spawn_entity",
    SpellEffects = "minecraft:spell_effects",
    Strength = "minecraft:strength",
    Tameable = "minecraft:tameable",
    Tamemount = "minecraft:tamemount",
    TargetNearbySensor = "minecraft:target_nearby_sensor",
    Teleport = "minecraft:teleport",
    TickWorld = "minecraft:tick_world",
    Timer = "minecraft:timer",
    TradeResupply = "minecraft:trade_resupply",
    TradeTable = "minecraft:trade_table",
    Trail = "minecraft:trail",
    Transformation = "minecraft:transformation",
    Trust = "minecraft:trust",
    Trusting = "minecraft:trusting",
    TypeFamily = "minecraft:type_family",
    UnderwaterMovement = "minecraft:underwater_movement",
    Variant = "minecraft:variant",
    WalkAnimationSpeed = "minecraft:walk_animation_speed",
    WantsJockey = "minecraft:wants_jockey",
    WaterMovement = "minecraft:water_movement",
    VariableMaxAutoStep = "minecraft:variable_max_auto_step",
    BehaviorAvoidBlock = "minecraft:behavior.avoid_block",
    BehaviorAvoidMobType = "minecraft:behavior.avoid_mob_type",
    BehaviorBarter = "minecraft:behavior.barter",
    BehaviorBeg = "minecraft:behavior.beg",
    BehaviorBreed = "minecraft:behavior.breed",
    BehaviorCelebrate = "minecraft:behavior.celebrate",
    BehaviorCelebrateSurvive = "minecraft:behavior.celebrate_survive",
    BehaviorChargeAttack = "minecraft:behavior.charge_attack",
    BehaviorChargeHeldItem = "minecraft:behavior.charge_held_item",
    BehaviorCircleAroundAnchor = "minecraft:behavior.circle_around_anchor",
    BehaviorControlledByPlayer = "minecraft:behavior.controlled_by_player",
    BehaviorCroak = "minecraft:behavior.croak",
    BehaviorDefendTrustedTarget = "minecraft:behavior.defend_trusted_target",
    BehaviorDefendVillageTarget = "minecraft:behavior.defend_village_target",
    BehaviorDelayedAttack = "minecraft:behavior.delayed_attack",
    BehaviorDig = "minecraft:behavior.dig",
    BehaviorDrinkMilk = "minecraft:behavior.drink_milk",
    BehaviorDragonChargePlayer = "minecraft:behavior.dragonchargeplayer",
    BehaviorDragondeath = "minecraft:behavior.dragondeath",
    BehaviorDragonflaming = "minecraft:behavior.dragonflaming",
    BehaviorDragonHoldingPattern = "minecraft:behavior.dragonholdingpattern",
    BehaviorDragonLanding = "minecraft:behavior.dragonlanding",
    BehaviorDragonScanning = "minecraft:behavior.dragonscanning",
    BehaviorDragonStrafePlayer = "minecraft:behavior.dragonstrafeplayer",
    BehaviorDragonTakeoff = "minecraft:behavior.dragontakeoff",
    BehaviorDrinkPotion = "minecraft:behavior.drink_potion",
    BehaviorDropItemFor = "minecraft:behavior.drop_item_for",
    BehaviorEatBlock = "minecraft:behavior.eat_block",
    BehaviorEatCarriedItem = "minecraft:behavior.eat_carried_item",
    BehaviorEatMob = "minecraft:behavior.eat_mob",
    BehaviorEmerge = "minecraft:behavior.emerge",
    BehaviorEndermanLeaveBlock = "minecraft:behavior.enderman_leave_block",
    BehaviorEndermanTakeBlock = "minecraft:behavior.enderman_take_block",
    BehaviorEquipItem = "minecraft:behavior.equip_item",
    BehaviorExploreOutskirts = "minecraft:behavior.explore_outskirts",
    BehaviorFertilizeFarmBlock = "minecraft:behavior.fertilize_farm_block",
    BehaviorFindCover = "minecraft:behavior.find_cover",
    BehaviorFindMount = "minecraft:behavior.find_mount",
    BehaviorFindUnderwaterTreasure = "minecraft:behavior.find_underwater_treasure",
    BehaviorFleeSun = "minecraft:behavior.flee_sun",
    BehaviorFloat = "minecraft:behavior.float",
    BehaviorFloatWander = "minecraft:behavior.float_wander",
    BehaviorFollowCaravan = "minecraft:behavior.follow_caravan",
    BehaviorFollowMob = "minecraft:behavior.follow_mob",
    BehaviorFollowOwner = "minecraft:behavior.follow_owner",
    BehaviorFollowParent = "minecraft:behavior.follow_parent",
    BehaviorFollowTargetCaptain = "minecraft:behavior.follow_target_captain",
    BehaviorGoAndGiveItemsToNoteblock = "minecraft:behavior.go_and_give_items_to_noteblock",
    BehaviorGoAndGiveItemsToOwner = "minecraft:behavior.go_and_give_items_to_owner",
    BehaviorGoHome = "minecraft:behavior.go_home",
    BehaviorGuardianAttack = "minecraft:behavior.guardian_attack",
    BehaviorHarvestFarmBlock = "minecraft:behavior.harvest_farm_block",
    BehaviorHide = "minecraft:behavior.hide",
    BehaviorHoldGround = "minecraft:behavior.hold_ground",
    BehaviorHurtByTarget = "minecraft:behavior.hurt_by_target",
    BehaviorInspectBookshelf = "minecraft:behavior.inspect_bookshelf",
    BehaviorInvestigateSuspiciousLocation = "minecraft:behavior.investigate_suspicious_location",
    BehaviorJumpToBlock = "minecraft:behavior.jump_to_block",
    BehaviorKnockbackRoar = "minecraft:behavior.knockback_roar",
    BehaviorLayDown = "minecraft:behavior.lay_down",
    BehaviorLayEgg = "minecraft:behavior.lay_egg",
    BehaviorLeapAtTarget = "minecraft:behavior.leap_at_target",
    BehaviorLookAtEntity = "minecraft:behavior.look_at_entity",
    BehaviorLookAtPlayer = "minecraft:behavior.look_at_player",
    BehaviorLookAtTarget = "minecraft:behavior.look_at_target",
    BehaviorLookAtTradingPlayer = "minecraft:behavior.look_at_trading_player",
    BehaviorMakeLove = "minecraft:behavior.make_love",
    BehaviorMeleeAttack = "minecraft:behavior.melee_attack",
    BehaviorMeleeBoxAttack = "minecraft:behavior.melee_box_attack",
    BehaviorMingle = "minecraft:behavior.mingle",
    BehaviorMountPathing = "minecraft:behavior.mount_pathing",
    BehaviorMoveIndoors = "minecraft:behavior.move_indoors",
    BehaviorMoveOutdoors = "minecraft:behavior.move_outdoors",
    BehaviorMoveThroughVillage = "minecraft:behavior.move_through_village",
    BehaviorMoveToBlock = "minecraft:behavior.move_to_block",
    BehaviorMoveToLand = "minecraft:behavior.move_to_land",
    BehaviorMoveToLiquid = "minecraft:behavior.move_to_liquid",
    BehaviorMoveToRandomBlock = "minecraft:behavior.move_to_random_block",
    BehaviorMoveToVillage = "minecraft:behavior.move_to_village",
    BehaviorMoveToWater = "minecraft:behavior.move_to_water",
    BehaviorMoveTowardsDwellingRestriction = "minecraft:behavior.move_towards_dwelling_restriction",
    BehaviorMoveTowardsHomeRestriction = "minecraft:behavior.move_towards_home_restriction",
    BehaviorMoveTowardsTarget = "minecraft:behavior.move_towards_target",
    BehaviorNap = "minecraft:behavior.nap",
    BehaviorNearestAttackableTarget = "minecraft:behavior.nearest_attackable_target",
    BehaviorNearestPrioritizedAttackableTarget =
        "minecraft:behavior.nearest_prioritized_attackable_target",
    BehaviorOcelotSitOnBlock = "minecraft:behavior.ocelot_sit_on_block",
    BehaviorOcelotAttack = "minecraft:behavior.ocelotattack",
    BehaviorOfferFlower = "minecraft:behavior.offer_flower",
    BehaviorOpenDoor = "minecraft:behavior.open_door",
    BehaviorOwnerHurtByTarget = "minecraft:behavior.owner_hurt_by_target",
    BehaviorOwnerHurtTarget = "minecraft:behavior.owner_hurt_target",
    BehaviorPanic = "minecraft:behavior.panic",
    BehaviorPeek = "minecraft:behavior.peek",
    BehaviorPetSleepWithOwner = "minecraft:behavior.pet_sleep_with_owner",
    BehaviorPickupItems = "minecraft:behavior.pickup_items",
    BehaviorPlay = "minecraft:behavior.play",
    BehaviorPlayDead = "minecraft:behavior.play_dead",
    BehaviorPlayerRideTamed = "minecraft:behavior.player_ride_tamed",
    BehaviorRaidGarden = "minecraft:behavior.raid_garden",
    BehaviorRamAttack = "minecraft:behavior.ram_attack",
    BehaviorRandomBreach = "minecraft:behavior.random_breach",
    BehaviorRandomFly = "minecraft:behavior.random_fly",
    BehaviorRandomHover = "minecraft:behavior.random_hover",
    BehaviorRandomLookAroundAndSit = "minecraft:behavior.random_look_around_and_sit",
    BehaviorRandomLookAround = "minecraft:behavior.random_look_around",
    BehaviorRandomSearchAndDig = "minecraft:behavior.random_search_and_dig",
    BehaviorRandomSitting = "minecraft:behavior.random_sitting",
    BehaviorRandomStroll = "minecraft:behavior.random_stroll",
    BehaviorRandomSwim = "minecraft:behavior.random_swim",
    BehaviorReceiveLove = "minecraft:behavior.receive_love",
    BehaviorRestrictOpenDoor = "minecraft:behavior.restrict_open_door",
    BehaviorRangedAttack = "minecraft:behavior.ranged_attack",
    BehaviorRestrictSun = "minecraft:behavior.restrict_sun",
    BehaviorRiseToLiquidLevel = "minecraft:behavior.rise_to_liquid_level",
    BehaviorRoar = "minecraft:behavior.roar",
    BehaviorRoll = "minecraft:behavior.roll",
    BehaviorRunAroundLikeCrazy = "minecraft:behavior.run_around_like_crazy",
    BehaviorScared = "minecraft:behavior.scared",
    BehaviorSendEvent = "minecraft:behavior.send_event",
    BehaviorShareItems = "minecraft:behavior.share_items",
    BehaviorSilverfishMergeWithStone = "minecraft:behavior.silverfish_merge_with_stone",
    BehaviorSilverfishWakeUpFriends = "minecraft:behavior.silverfish_wake_up_friends",
    BehaviorSkeletonHorseTrap = "minecraft:behavior.skeleton_horse_trap",
    BehaviorSleep = "minecraft:behavior.sleep",
    BehaviorSlimeAttack = "minecraft:behavior.slime_attack",
    BehaviorSlimeFloat = "minecraft:behavior.slime_float",
    BehaviorSlimeKeepOnJumping = "minecraft:behavior.slime_keep_on_jumping",
    BehaviorSlimeRandomDirection = "minecraft:behavior.slime_random_direction",
    BehaviorSnacking = "minecraft:behavior.snacking",
    BehaviorSneeze = "minecraft:behavior.sneeze",
    BehaviorSniff = "minecraft:behavior.sniff",
    BehaviorSonicBoom = "minecraft:behavior.sonic_boom",
    BehaviorSquidDive = "minecraft:behavior.squid_dive",
    BehaviorSquidFlee = "minecraft:behavior.squid_flee",
    BehaviorSquidIdle = "minecraft:behavior.squid_idle",
    BehaviorSquidMoveAwayFromGround = "minecraft:behavior.squid_move_away_from_ground",
    BehaviorSquidOutOfWater = "minecraft:behavior.squid_out_of_water",
    BehaviorStalkAndPounceOnTarget = "minecraft:behavior.stalk_and_pounce_on_target",
    BehaviorStayNearNoteblock = "minecraft:behavior.stay_near_noteblock",
    BehaviorStayWhileSitting = "minecraft:behavior.stay_while_sitting",
    BehaviorStompAttack = "minecraft:behavior.stomp_attack",
    BehaviorStompTurtleEgg = "minecraft:behavior.stomp_turtle_egg",
    BehaviorStrollTowardsVillage = "minecraft:behavior.stroll_towards_village",
    BehaviorSummonEntity = "minecraft:behavior.summon_entity",
    BehaviorSwell = "minecraft:behavior.swell",
    BehaviorSwimIdle = "minecraft:behavior.swim_idle",
    BehaviorSwimWander = "minecraft:behavior.swim_wander",
    BehaviorSwimWithEntity = "minecraft:behavior.swim_with_entity",
    BehaviorSwoopAttack = "minecraft:behavior.swoop_attack",
    BehaviorTakeFlower = "minecraft:behavior.take_flower",
    BehaviorTargetWhenPushed = "minecraft:behavior.target_when_pushed",
    BehaviorTempt = "minecraft:behavior.tempt",
    BehaviorTimerFlag1 = "minecraft:behavior.timer_flag_1",
    BehaviorTimerFlag2 = "minecraft:behavior.timer_flag_2",
    BehaviorTimerFlag3 = "minecraft:behavior.timer_flag_3",
    BehaviorTradeInterest = "minecraft:behavior.trade_interest",
    BehaviorTradeWithPlayer = "minecraft:behavior.trade_with_player",
    BehaviorVexCopyOwnerTarget = "minecraft:behavior.vex_copy_owner_target",
    BehaviorVexRandomMove = "minecraft:behavior.vex_random_move",
    BehaviorWitherRandomAttackPosGoal = "minecraft:behavior.wither_random_attack_pos_goal",
    BehaviorWitherTargetHighestDamage = "minecraft:behavior.wither_target_highest_damage",
    BehaviorWork = "minecraft:behavior.work",
    BehaviorWorkComposter = "minecraft:behavior.work_composter",
];
