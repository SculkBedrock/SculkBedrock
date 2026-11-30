//! 密度函数 DAG 编译器：Hash-Consing 去重、噪声索引绑定、样条扁平化与缓存槽分配。

use std::collections::{BTreeMap, HashMap};

use crate::error::WorldgenError;
use crate::noise::NoiseId;
use crate::pack::loader::ClosureNode;
use crate::schema::density_function::{
    CacheMarkerKind, CoordinateAxis, DensityNode, DistanceMetric, RarityValueMapper, SplineSpec,
    SplineValueSpec, StructuredDensityNode,
};
use crate::schema::legacy_pack_adapter::canonical_resource_id;
use crate::schema::noise_settings::NoiseRouterSpec;

use super::spline::{CompiledSpline, CompiledSplinePoint, SplinePointTarget, SplineTable};

/// 编译期分配的不可变密度算子下标。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub u32);

/// 扁平字节码操作（所有字符串引用均已解析为密集整型下标）。
#[derive(Clone, Debug, PartialEq)]
pub enum DensityOp {
    Constant(f64),
    Abs(NodeId),
    Square(NodeId),
    Cube(NodeId),
    HalfNegative(NodeId),
    QuarterNegative(NodeId),
    Squeeze(NodeId),
    Negate(NodeId),
    Invert(NodeId),
    Add(NodeId, NodeId),
    Sub(NodeId, NodeId),
    Mul(NodeId, NodeId),
    Div(NodeId, NodeId),
    Min(NodeId, NodeId),
    Max(NodeId, NodeId),
    Lerp {
        alpha: NodeId,
        first: NodeId,
        second: NodeId,
    },
    Clamp {
        input: NodeId,
        min: f64,
        max: f64,
    },
    YClampedGradient {
        from_y: i32,
        to_y: i32,
        from_value: f64,
        to_value: f64,
    },
    AxisGradient {
        axis: CoordinateAxis,
        from_coord: i32,
        to_coord: i32,
        from_value: f64,
        to_value: f64,
    },
    Noise {
        noise: NoiseId,
        xz_scale: f64,
        y_scale: f64,
    },
    ShiftedNoise {
        noise: NoiseId,
        xz_scale: f64,
        y_scale: f64,
        shift_x: NodeId,
        shift_y: NodeId,
        shift_z: NodeId,
    },
    ShiftA(NoiseId),
    ShiftB(NoiseId),
    Shift(NoiseId),
    OldBlendedNoise {
        blended_idx: u32,
    },
    WeirdScaledSampler {
        mapper: RarityValueMapper,
        noise: NoiseId,
        input: NodeId,
    },
    IntervalSelect {
        input: NodeId,
        thresholds_start: u32,
        thresholds_len: u16,
        funcs_start: u32,
        funcs_len: u16,
    },
    Spline(u32),
    RangeChoice {
        input: NodeId,
        min_inclusive: f64,
        max_exclusive: f64,
        when_in_range: NodeId,
        when_out_of_range: NodeId,
    },
    Cache {
        kind: CacheMarkerKind,
        slot: u32,
        arg: NodeId,
    },
    BlendAlpha,
    BlendOffset,
    BlendDensity(NodeId),
    Beardifier,
    EndIslands {
        include_main_island: bool,
    },
    Slice {
        axis: CoordinateAxis,
        coord: i32,
        input: NodeId,
    },
    DistanceToPoint {
        metric: DistanceMetric,
        point: [f64; 3],
    },
    FindTopSurface {
        density: NodeId,
        upper_bound: NodeId,
        lower_bound: i32,
        cell_height: i32,
    },
}

/// 用于 Hash-Consing 去重的可散列结构键（浮点转 bit 模式保证 NaN 安全和跨运行一致性）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DedupeKey {
    Constant(u64),
    Unary(u8, u32),
    Binary(u8, u32, u32),
    Lerp(u32, u32, u32),
    Clamp(u32, u64, u64),
    YGrad(i32, i32, u64, u64),
    AxisGrad(u8, i32, i32, u64, u64),
    Noise(u32, u64, u64),
    ShiftedNoise(u32, u64, u64, u32, u32, u32),
    ShiftKind(u8, u32),
    Blended(u32),
    WeirdScaled(u8, u32, u32),
    IntervalSelect(u32, Vec<u64>, Vec<u32>),
    Spline(u32),
    RangeChoice(u32, u64, u64, u32, u32),
    Cache(u8, u32),
    BlendAlpha,
    BlendOffset,
    BlendDensity(u32),
    Beardifier,
    EndIslands(bool),
    Slice(u8, i32, u32),
    Distance(u8, [u64; 3]),
    FindTopSurface(u32, u32, i32, i32),
}

/// 命名路由槽固定编号，消除运行时字典查找。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RouterSlot {
    Barrier,
    FluidLevelFloodedness,
    FluidLevelSpread,
    Lava,
    Temperature,
    Vegetation,
    Continents,
    Erosion,
    Depth,
    Ridges,
    InitialDensityWithoutJaggedness,
    FinalDensity,
    VeinToggle,
    VeinRidged,
    VeinGap,
}

/// 不可变编译后密度求值计划，供所有 Worker 线程无锁共享。
#[derive(Clone, Debug, Default)]
pub struct DensityPlan {
    pub ops: Vec<DensityOp>,
    pub splines: SplineTable,
    pub thresholds_pool: Vec<f64>,
    pub interval_funcs_pool: Vec<NodeId>,
    pub noise_names: Vec<String>,
    pub blended_specs: Vec<(f64, f64, f64, f64, f64)>,
    pub router_slots: BTreeMap<String, NodeId>,
    pub cache_2d_count: usize,
    pub cache_once_count: usize,
    pub flat_cache_count: usize,
    pub interpolated_nodes: Vec<NodeId>,
    pub interpolated_cell_sizes: Vec<(i32, i32)>,
    pub interpolated_slots: usize,
    pub cell_cache_count: usize,
    pub is_y_independent: Vec<bool>,
}

impl DensityPlan {
    /// 编译噪声路由器、附带命名密度节点及可达闭包节点为扁平 DAG `DensityPlan`。
    pub fn compile_with_extras(
        router: &NoiseRouterSpec,
        extra_roots: &[String],
        closure: &BTreeMap<String, ClosureNode>,
    ) -> Result<Self, WorldgenError> {
        let mut compiler = PlanCompiler::new(closure);
        let mut router_slots = BTreeMap::new();
        for (name, node) in router.iter_named() {
            let id = compiler.compile_node(node)?;
            router_slots.insert(name.to_string(), id);
        }
        for root_ref in extra_roots {
            let id_str = canonical_resource_id(root_ref);
            if !router_slots.contains_key(&id_str) && closure.contains_key(&id_str) {
                let id = compiler.compile_node(&DensityNode::Reference(id_str.clone()))?;
                router_slots.insert(id_str, id);
            }
        }
        Ok(compiler.finish(router_slots))
    }

    /// 编译噪声路由器及可达闭包节点为扁平 DAG `DensityPlan`。
    pub fn compile(
        router: &NoiseRouterSpec,
        closure: &BTreeMap<String, ClosureNode>,
    ) -> Result<Self, WorldgenError> {
        Self::compile_with_extras(router, &[], closure)
    }

    pub fn node_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn slot(&self, name: &str) -> Option<NodeId> {
        self.router_slots.get(name).copied()
    }
}

struct PlanCompiler<'a> {
    closure: &'a BTreeMap<String, ClosureNode>,
    ops: Vec<DensityOp>,
    dedupe: HashMap<DedupeKey, NodeId>,
    ref_cache: HashMap<String, NodeId>,
    visiting: Vec<String>,
    noise_map: HashMap<String, NoiseId>,
    noise_names: Vec<String>,
    blended_map: HashMap<[u64; 5], u32>,
    blended_specs: Vec<(f64, f64, f64, f64, f64)>,
    splines: SplineTable,
    thresholds_pool: Vec<f64>,
    interval_funcs_pool: Vec<NodeId>,
    cache_2d_count: usize,
    cache_once_count: usize,
    flat_cache_count: usize,
    interpolated_nodes: Vec<NodeId>,
    interpolated_cell_sizes: Vec<(i32, i32)>,
    interpolated_slots: usize,
    cell_cache_count: usize,
}

impl<'a> PlanCompiler<'a> {
    fn new(closure: &'a BTreeMap<String, ClosureNode>) -> Self {
        Self {
            closure,
            ops: Vec::with_capacity(256),
            dedupe: HashMap::with_capacity(256),
            ref_cache: HashMap::with_capacity(64),
            visiting: Vec::new(),
            noise_map: HashMap::new(),
            noise_names: Vec::new(),
            blended_map: HashMap::new(),
            blended_specs: Vec::new(),
            splines: SplineTable::default(),
            thresholds_pool: Vec::new(),
            interval_funcs_pool: Vec::new(),
            cache_2d_count: 0,
            cache_once_count: 0,
            flat_cache_count: 0,
            interpolated_nodes: Vec::new(),
            interpolated_cell_sizes: Vec::new(),
            interpolated_slots: 0,
            cell_cache_count: 0,
        }
    }

    fn finish(self, router_slots: BTreeMap<String, NodeId>) -> DensityPlan {
        let mut is_y_independent = Vec::with_capacity(self.ops.len());
        for op in &self.ops {
            let indep = match op {
                DensityOp::Constant(_)
                | DensityOp::ShiftA(_)
                | DensityOp::ShiftB(_)
                | DensityOp::BlendAlpha
                | DensityOp::BlendOffset
                | DensityOp::EndIslands { .. }
                | DensityOp::FindTopSurface { .. } => true,
                DensityOp::YClampedGradient { .. }
                | DensityOp::Shift(_)
                | DensityOp::OldBlendedNoise { .. }
                | DensityOp::WeirdScaledSampler { .. }
                | DensityOp::Beardifier
                | DensityOp::DistanceToPoint { .. } => false,
                DensityOp::Abs(a)
                | DensityOp::Square(a)
                | DensityOp::Cube(a)
                | DensityOp::HalfNegative(a)
                | DensityOp::QuarterNegative(a)
                | DensityOp::Squeeze(a)
                | DensityOp::Negate(a)
                | DensityOp::Invert(a)
                | DensityOp::Clamp { input: a, .. }
                | DensityOp::BlendDensity(a) => is_y_independent[a.0 as usize],
                DensityOp::Add(a, b)
                | DensityOp::Sub(a, b)
                | DensityOp::Mul(a, b)
                | DensityOp::Div(a, b)
                | DensityOp::Min(a, b)
                | DensityOp::Max(a, b) => {
                    is_y_independent[a.0 as usize] && is_y_independent[b.0 as usize]
                }
                DensityOp::Lerp {
                    alpha,
                    first,
                    second,
                } => {
                    is_y_independent[alpha.0 as usize]
                        && is_y_independent[first.0 as usize]
                        && is_y_independent[second.0 as usize]
                }
                DensityOp::AxisGradient { axis, .. } => *axis != CoordinateAxis::Y,
                DensityOp::Noise { y_scale, .. } => *y_scale == 0.0,
                DensityOp::ShiftedNoise {
                    y_scale,
                    shift_x,
                    shift_y,
                    shift_z,
                    ..
                } => {
                    *y_scale == 0.0
                        && is_y_independent[shift_x.0 as usize]
                        && is_y_independent[shift_y.0 as usize]
                        && is_y_independent[shift_z.0 as usize]
                }
                DensityOp::IntervalSelect {
                    input,
                    funcs_start,
                    funcs_len,
                    ..
                } => {
                    let mut ok = is_y_independent[input.0 as usize];
                    if ok {
                        let fs = &self.interval_funcs_pool
                            [*funcs_start as usize..(*funcs_start as usize + *funcs_len as usize)];
                        for f in fs {
                            if !is_y_independent[f.0 as usize] {
                                ok = false;
                                break;
                            }
                        }
                    }
                    ok
                }
                DensityOp::Spline(idx) => {
                    let mut ok = true;
                    self.splines.for_each_coord_node(*idx, &mut |cid| {
                        if !is_y_independent[cid.0 as usize] {
                            ok = false;
                        }
                    });
                    ok
                }
                DensityOp::RangeChoice {
                    input,
                    when_in_range,
                    when_out_of_range,
                    ..
                } => {
                    is_y_independent[input.0 as usize]
                        && is_y_independent[when_in_range.0 as usize]
                        && is_y_independent[when_out_of_range.0 as usize]
                }
                DensityOp::Cache { kind, arg, .. } => match kind {
                    CacheMarkerKind::FlatCache => true,
                    _ => is_y_independent[arg.0 as usize],
                },
                DensityOp::Slice { axis, input, .. } => {
                    *axis == CoordinateAxis::Y || is_y_independent[input.0 as usize]
                }
            };
            is_y_independent.push(indep);
        }
        DensityPlan {
            ops: self.ops,
            splines: self.splines,
            thresholds_pool: self.thresholds_pool,
            interval_funcs_pool: self.interval_funcs_pool,
            noise_names: self.noise_names,
            blended_specs: self.blended_specs,
            router_slots,
            cache_2d_count: self.cache_2d_count,
            cache_once_count: self.cache_once_count,
            flat_cache_count: self.flat_cache_count,
            interpolated_nodes: self.interpolated_nodes,
            interpolated_cell_sizes: self.interpolated_cell_sizes,
            interpolated_slots: self.interpolated_slots,
            cell_cache_count: self.cell_cache_count,
            is_y_independent,
        }
    }

    fn intern_noise(&mut self, name: &str) -> NoiseId {
        let canonical = canonical_resource_id(name);
        if let Some(&id) = self.noise_map.get(&canonical) {
            return id;
        }
        let id = NoiseId(self.noise_names.len() as u32);
        self.noise_names.push(canonical.clone());
        self.noise_map.insert(canonical, id);
        id
    }

    fn intern_blended(
        &mut self,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear: f64,
    ) -> u32 {
        let key = [
            xz_scale.to_bits(),
            y_scale.to_bits(),
            xz_factor.to_bits(),
            y_factor.to_bits(),
            smear.to_bits(),
        ];
        if let Some(&id) = self.blended_map.get(&key) {
            return id;
        }
        let id = self.blended_specs.len() as u32;
        self.blended_specs
            .push((xz_scale, y_scale, xz_factor, y_factor, smear));
        self.blended_map.insert(key, id);
        id
    }

    fn push_op(&mut self, key: DedupeKey, op: DensityOp) -> NodeId {
        if let Some(&id) = self.dedupe.get(&key) {
            return id;
        }
        let id = NodeId(self.ops.len() as u32);
        self.ops.push(op);
        self.dedupe.insert(key, id);
        id
    }

    fn compile_node(&mut self, node: &DensityNode) -> Result<NodeId, WorldgenError> {
        match node {
            DensityNode::Constant(v) => Ok(self.push_op(
                DedupeKey::Constant(v.to_bits()),
                DensityOp::Constant(*v),
            )),
            DensityNode::Reference(raw) => {
                let id_str = canonical_resource_id(raw);
                if let Some(&cached) = self.ref_cache.get(&id_str) {
                    return Ok(cached);
                }
                if self.visiting.contains(&id_str) {
                    return Err(WorldgenError::CycleDetected(id_str));
                }
                let target = self
                    .closure
                    .get(&id_str)
                    .ok_or_else(|| WorldgenError::UnresolvedReference {
                        from: "density_compiler".to_string(),
                        reference: id_str.clone(),
                    })?;
                self.visiting.push(id_str.clone());
                let compiled = self.compile_node(&target.node);
                self.visiting.pop();
                let node_id = compiled?;
                self.ref_cache.insert(id_str, node_id);
                Ok(node_id)
            }
            DensityNode::Structured(s) => self.compile_structured(s),
        }
    }

    fn compile_structured(&mut self, s: &StructuredDensityNode) -> Result<NodeId, WorldgenError> {
        match s {
            StructuredDensityNode::Constant { argument } => Ok(self.push_op(
                DedupeKey::Constant(argument.to_bits()),
                DensityOp::Constant(*argument),
            )),
            StructuredDensityNode::Abs { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(1, a.0), DensityOp::Abs(a)))
            }
            StructuredDensityNode::Square { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(2, a.0), DensityOp::Square(a)))
            }
            StructuredDensityNode::Cube { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(3, a.0), DensityOp::Cube(a)))
            }
            StructuredDensityNode::HalfNegative { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(4, a.0), DensityOp::HalfNegative(a)))
            }
            StructuredDensityNode::QuarterNegative { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(5, a.0), DensityOp::QuarterNegative(a)))
            }
            StructuredDensityNode::Squeeze { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(6, a.0), DensityOp::Squeeze(a)))
            }
            StructuredDensityNode::Negate { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(7, a.0), DensityOp::Negate(a)))
            }
            StructuredDensityNode::Invert { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::Unary(8, a.0), DensityOp::Invert(a)))
            }
            StructuredDensityNode::Add {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(1, a.0, b.0), DensityOp::Add(a, b)))
            }
            StructuredDensityNode::Sub {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(2, a.0, b.0), DensityOp::Sub(a, b)))
            }
            StructuredDensityNode::Mul {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(3, a.0, b.0), DensityOp::Mul(a, b)))
            }
            StructuredDensityNode::Div {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(4, a.0, b.0), DensityOp::Div(a, b)))
            }
            StructuredDensityNode::Min {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(5, a.0, b.0), DensityOp::Min(a, b)))
            }
            StructuredDensityNode::Max {
                argument1,
                argument2,
            } => {
                let a = self.compile_node(argument1)?;
                let b = self.compile_node(argument2)?;
                Ok(self.push_op(DedupeKey::Binary(6, a.0, b.0), DensityOp::Max(a, b)))
            }
            StructuredDensityNode::Lerp {
                alpha,
                first,
                second,
            } => {
                let al = self.compile_node(alpha)?;
                let f = self.compile_node(first)?;
                let se = self.compile_node(second)?;
                Ok(self.push_op(
                    DedupeKey::Lerp(al.0, f.0, se.0),
                    DensityOp::Lerp {
                        alpha: al,
                        first: f,
                        second: se,
                    },
                ))
            }
            StructuredDensityNode::Clamp { input, min, max } => {
                let i = self.compile_node(input)?;
                Ok(self.push_op(
                    DedupeKey::Clamp(i.0, min.to_bits(), max.to_bits()),
                    DensityOp::Clamp {
                        input: i,
                        min: *min,
                        max: *max,
                    },
                ))
            }
            StructuredDensityNode::YClampedGradient {
                from_y,
                to_y,
                from_value,
                to_value,
            } => Ok(self.push_op(
                DedupeKey::YGrad(*from_y, *to_y, from_value.to_bits(), to_value.to_bits()),
                DensityOp::YClampedGradient {
                    from_y: *from_y,
                    to_y: *to_y,
                    from_value: *from_value,
                    to_value: *to_value,
                },
            )),
            StructuredDensityNode::AxisGradient {
                axis,
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
            } => {
                let ax = *axis as u8;
                Ok(self.push_op(
                    DedupeKey::AxisGrad(
                        ax,
                        *from_coordinate,
                        *to_coordinate,
                        from_value.to_bits(),
                        to_value.to_bits(),
                    ),
                    DensityOp::AxisGradient {
                        axis: *axis,
                        from_coord: *from_coordinate,
                        to_coord: *to_coordinate,
                        from_value: *from_value,
                        to_value: *to_value,
                    },
                ))
            }
            StructuredDensityNode::Noise {
                noise,
                xz_scale,
                y_scale,
            } => {
                let nid = self.intern_noise(noise);
                Ok(self.push_op(
                    DedupeKey::Noise(nid.0, xz_scale.to_bits(), y_scale.to_bits()),
                    DensityOp::Noise {
                        noise: nid,
                        xz_scale: *xz_scale,
                        y_scale: *y_scale,
                    },
                ))
            }
            StructuredDensityNode::ShiftedNoise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_y,
                shift_z,
            } => {
                let nid = self.intern_noise(noise);
                let sx = self.compile_node(shift_x)?;
                let sy = self.compile_node(shift_y)?;
                let sz = self.compile_node(shift_z)?;
                Ok(self.push_op(
                    DedupeKey::ShiftedNoise(
                        nid.0,
                        xz_scale.to_bits(),
                        y_scale.to_bits(),
                        sx.0,
                        sy.0,
                        sz.0,
                    ),
                    DensityOp::ShiftedNoise {
                        noise: nid,
                        xz_scale: *xz_scale,
                        y_scale: *y_scale,
                        shift_x: sx,
                        shift_y: sy,
                        shift_z: sz,
                    },
                ))
            }
            StructuredDensityNode::ShiftA { argument } => {
                let nid = self.intern_noise(argument);
                Ok(self.push_op(DedupeKey::ShiftKind(1, nid.0), DensityOp::ShiftA(nid)))
            }
            StructuredDensityNode::ShiftB { argument } => {
                let nid = self.intern_noise(argument);
                Ok(self.push_op(DedupeKey::ShiftKind(2, nid.0), DensityOp::ShiftB(nid)))
            }
            StructuredDensityNode::Shift { argument } => {
                let nid = self.intern_noise(argument);
                Ok(self.push_op(DedupeKey::ShiftKind(3, nid.0), DensityOp::Shift(nid)))
            }
            StructuredDensityNode::OldBlendedNoise {
                xz_scale,
                y_scale,
                xz_factor,
                y_factor,
                smear_scale_multiplier,
            } => {
                let bid = self.intern_blended(
                    *xz_scale,
                    *y_scale,
                    *xz_factor,
                    *y_factor,
                    *smear_scale_multiplier,
                );
                Ok(self.push_op(
                    DedupeKey::Blended(bid),
                    DensityOp::OldBlendedNoise { blended_idx: bid },
                ))
            }
            StructuredDensityNode::WeirdScaledSampler {
                rarity_value_mapper,
                noise,
                input,
            } => {
                let nid = self.intern_noise(noise);
                let i = self.compile_node(input)?;
                let m_tag = match rarity_value_mapper {
                    RarityValueMapper::Type1 => 1,
                    RarityValueMapper::Type2 => 2,
                };
                Ok(self.push_op(
                    DedupeKey::WeirdScaled(m_tag, nid.0, i.0),
                    DensityOp::WeirdScaledSampler {
                        mapper: *rarity_value_mapper,
                        noise: nid,
                        input: i,
                    },
                ))
            }
            StructuredDensityNode::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                let inp = self.compile_node(input)?;
                let mut compiled_funcs = Vec::with_capacity(functions.len());
                for f in functions {
                    compiled_funcs.push(self.compile_node(f)?);
                }
                let key = DedupeKey::IntervalSelect(
                    inp.0,
                    thresholds.iter().map(|v| v.to_bits()).collect(),
                    compiled_funcs.iter().map(|n| n.0).collect(),
                );
                if let Some(&existing) = self.dedupe.get(&key) {
                    return Ok(existing);
                }
                let t_start = self.thresholds_pool.len() as u32;
                self.thresholds_pool.extend_from_slice(thresholds);
                let f_start = self.interval_funcs_pool.len() as u32;
                self.interval_funcs_pool.extend_from_slice(&compiled_funcs);
                Ok(self.push_op(
                    key,
                    DensityOp::IntervalSelect {
                        input: inp,
                        thresholds_start: t_start,
                        thresholds_len: thresholds.len() as u16,
                        funcs_start: f_start,
                        funcs_len: compiled_funcs.len() as u16,
                    },
                ))
            }
            StructuredDensityNode::Spline { spline } => {
                let sp_idx = self.compile_spline(spline)?;
                Ok(self.push_op(DedupeKey::Spline(sp_idx), DensityOp::Spline(sp_idx)))
            }
            StructuredDensityNode::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let inp = self.compile_node(input)?;
                let in_r = self.compile_node(when_in_range)?;
                let out_r = self.compile_node(when_out_of_range)?;
                Ok(self.push_op(
                    DedupeKey::RangeChoice(
                        inp.0,
                        min_inclusive.to_bits(),
                        max_exclusive.to_bits(),
                        in_r.0,
                        out_r.0,
                    ),
                    DensityOp::RangeChoice {
                        input: inp,
                        min_inclusive: *min_inclusive,
                        max_exclusive: *max_exclusive,
                        when_in_range: in_r,
                        when_out_of_range: out_r,
                    },
                ))
            }
            StructuredDensityNode::CacheMarker {
                kind,
                argument,
                cell_size_xz,
                cell_size_y,
            } => {
                let arg = self.compile_node(argument)?;
                let k_tag = *kind as u8;
                let key = DedupeKey::Cache(k_tag, arg.0);
                if let Some(&existing) = self.dedupe.get(&key) {
                    return Ok(existing);
                }
                let slot = match kind {
                    CacheMarkerKind::Cache2d => {
                        let s = self.cache_2d_count as u32;
                        self.cache_2d_count += 1;
                        s
                    }
                    CacheMarkerKind::CacheOnce => {
                        let s = self.cache_once_count as u32;
                        self.cache_once_count += 1;
                        s
                    }
                    CacheMarkerKind::FlatCache => {
                        let s = self.flat_cache_count as u32;
                        self.flat_cache_count += 1;
                        s
                    }
                    CacheMarkerKind::Interpolated => {
                        let s = self.interpolated_slots as u32;
                        self.interpolated_slots += 1;
                        self.interpolated_nodes.push(arg);
                        self.interpolated_cell_sizes
                            .push((cell_size_xz.unwrap_or(0), cell_size_y.unwrap_or(0)));
                        s
                    }
                    CacheMarkerKind::CacheAllInCell => {
                        let s = self.cell_cache_count as u32;
                        self.cell_cache_count += 1;
                        s
                    }
                };
                Ok(self.push_op(
                    key,
                    DensityOp::Cache {
                        kind: *kind,
                        slot,
                        arg,
                    },
                ))
            }
            StructuredDensityNode::BlendAlpha => {
                Ok(self.push_op(DedupeKey::BlendAlpha, DensityOp::BlendAlpha))
            }
            StructuredDensityNode::BlendOffset => {
                Ok(self.push_op(DedupeKey::BlendOffset, DensityOp::BlendOffset))
            }
            StructuredDensityNode::BlendDensity { argument } => {
                let a = self.compile_node(argument)?;
                Ok(self.push_op(DedupeKey::BlendDensity(a.0), DensityOp::BlendDensity(a)))
            }
            StructuredDensityNode::Beardifier => {
                Ok(self.push_op(DedupeKey::Beardifier, DensityOp::Beardifier))
            }
            StructuredDensityNode::EndIslands {
                include_main_island,
            } => Ok(self.push_op(
                DedupeKey::EndIslands(*include_main_island),
                DensityOp::EndIslands {
                    include_main_island: *include_main_island,
                },
            )),
            StructuredDensityNode::Slice {
                axis,
                coordinate,
                input,
            } => {
                let inp = self.compile_node(input)?;
                Ok(self.push_op(
                    DedupeKey::Slice(*axis as u8, *coordinate, inp.0),
                    DensityOp::Slice {
                        axis: *axis,
                        coord: *coordinate,
                        input: inp,
                    },
                ))
            }
            StructuredDensityNode::DistanceToPoint { metric, point } => {
                let m = *metric as u8;
                Ok(self.push_op(
                    DedupeKey::Distance(
                        m,
                        [point[0].to_bits(), point[1].to_bits(), point[2].to_bits()],
                    ),
                    DensityOp::DistanceToPoint {
                        metric: *metric,
                        point: *point,
                    },
                ))
            }
            StructuredDensityNode::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                let d = self.compile_node(density)?;
                let u = self.compile_node(upper_bound)?;
                Ok(self.push_op(
                    DedupeKey::FindTopSurface(d.0, u.0, *lower_bound, *cell_height),
                    DensityOp::FindTopSurface {
                        density: d,
                        upper_bound: u,
                        lower_bound: *lower_bound,
                        cell_height: (*cell_height).max(1),
                    },
                ))
            }
        }
    }

    fn compile_spline(&mut self, sp: &SplineSpec) -> Result<u32, WorldgenError> {
        let coord = self.compile_node(&sp.coordinate)?;
        let mut compiled_pts = Vec::with_capacity(sp.points.len());
        for pt in &sp.points {
            let val = match &pt.value {
                SplineValueSpec::Number(n) => SplinePointTarget::Constant(*n as f32),
                SplineValueSpec::Nested(nested) => {
                    SplinePointTarget::Nested(self.compile_spline(nested)?)
                }
            };
            compiled_pts.push(CompiledSplinePoint {
                location: pt.location,
                value: val,
                derivative: pt.derivative,
            });
        }
        let points_start = self.splines.points.len() as u32;
        let points_len = compiled_pts.len() as u16;
        self.splines.points.extend(compiled_pts);
        let idx = self.splines.splines.len() as u32;
        self.splines.splines.push(CompiledSpline {
            coordinate_node: coord,
            points_start,
            points_len,
        });
        Ok(idx)
    }
}
