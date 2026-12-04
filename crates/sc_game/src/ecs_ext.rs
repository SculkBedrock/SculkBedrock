//! ECS 组件写入辅助：统一「替换/按需替换」语义。
//!
//! ECS component-write helpers: one definition of the
//! "replace / replace-when-changed" semantics.
//!
//! 组件的权威写入应保持「单实例」：先移除再添加，避免同一实体出现重复行。
//! 组件值未变化时跳过写入，避免无意义地触发订阅者与索引重建。
//!
//! Authoritative component writes keep a **single instance**: remove then add,
//! so one entity never carries duplicate rows. Writes are skipped when the
//! value is unchanged, avoiding pointless subscriber and index churn.

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;

/// 无条件替换组件（先移除再添加）。
///
/// Unconditionally replaces a component (remove, then add).
#[inline]
pub fn replace_component<T: Component>(world: &World, entity: &EntityId, value: T) {
    world.remove_component::<T>(entity);
    world.add_component(entity, value);
}

/// 仅在值变化时替换组件；返回是否发生写入。
///
/// Replaces a component only when the value changed; returns whether a write
/// happened.
#[inline]
pub fn set_component_if_changed<T>(world: &World, entity: &EntityId, value: T) -> bool
where
    T: Component + PartialEq,
{
    let unchanged = world
        .get_component::<T>(entity)
        .is_some_and(|current| *current == value);
    if unchanged {
        return false;
    }
    replace_component(world, entity, value);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::component::Component;

    #[derive(Component, Clone, Debug, PartialEq)]
    struct Counter(u32);

    #[test]
    fn changed_value_replaces_the_single_component_row() {
        let world = World::new();
        let entity = world.spawn(Counter(1));

        assert!(!set_component_if_changed(&world, &entity, Counter(1)));
        assert!(set_component_if_changed(&world, &entity, Counter(2)));
        assert_eq!(world.get_component::<Counter>(&entity).unwrap().0, 2);

        replace_component(&world, &entity, Counter(3));
        assert_eq!(world.get_component::<Counter>(&entity).unwrap().0, 3);
    }
}
