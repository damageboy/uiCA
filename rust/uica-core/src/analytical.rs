use std::collections::{BTreeMap, BTreeSet};

use crate::micro_arch::{LsdUnrollEntry, MicroArchConfig};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionPortUsage {
    pub port_data: BTreeMap<String, i32>,
    pub uops: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnalyticalInstruction {
    pub size: u32,
    pub macro_fused_with_prev: bool,
    pub macro_fused_with_next: bool,
    pub macro_fusible_with_next: bool,
    pub is_branch: bool,
    pub complex_decoder: bool,
    pub n_available_simple_decoders: u32,
    pub uops_mite: u32,
    pub uops_ms: u32,
    pub can_be_used_by_lsd: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrontendLimits {
    pub decoder: Option<f64>,
    pub dsb: Option<f64>,
    pub lsd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatencyGraphEdge {
    pub source: String,
    pub target: String,
    pub cost: i32,
    pub time: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LatencyGraph {
    pub nodes_for_instr: Vec<Vec<String>>,
    pub edges_for_node: BTreeMap<String, Vec<LatencyGraphEdge>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnalyticalMemOperand {
    pub base: Option<String>,
    pub index: Option<String>,
    pub disp: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnalyticalLatencyInstruction {
    pub instr_str: String,
    pub uops: i32,
    pub input_operands: Vec<String>,
    /// Python parity: `Instr.inputRegOperands`, excluding memory address/data
    /// operands. Used by `AbstractValueGenerator.__computeAbstractValue`.
    pub abstract_value_input_operands: Vec<String>,
    pub output_operands: Vec<String>,
    pub input_mem_operands: Vec<AnalyticalMemOperand>,
    pub mem_addr_operands: Vec<String>,
    pub mem_addr_latency_pairs: BTreeSet<(String, String)>,
    pub latencies: BTreeMap<(String, String), i32>,
    pub implicit_rsp_change: i32,
    pub non_implicit_input_operands: BTreeSet<String>,
    pub may_be_eliminated: bool,
    pub eliminated_move_input: Option<String>,
    pub eliminated_move_output_is_32_bit: bool,
    pub immediate: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaximumLatencyResult {
    pub max_cycle_ratio: f64,
    pub edges_on_max_cycle: Vec<LatencyGraphEdge>,
    pub strongly_connected_components: Vec<Vec<String>>,
}

pub fn compute_port_usage_limit(instructions: &[InstructionPortUsage]) -> f64 {
    let mut port_usage: Vec<(BTreeSet<char>, i32)> = Vec::new();

    for instruction in instructions {
        for (ports, n_uops) in &instruction.port_data {
            let port_set = normalize_port_set(ports);
            if port_set.is_empty() {
                continue;
            }

            if let Some((_, total)) = port_usage.iter_mut().find(|(set, _)| *set == port_set) {
                *total += *n_uops;
            } else {
                port_usage.push((port_set, *n_uops));
            }
        }
    }

    if port_usage.is_empty() {
        return 0.0;
    }

    let mut limit: f64 = 0.0;

    for (left_set, _) in &port_usage {
        for (right_set, _) in &port_usage {
            let candidate: BTreeSet<char> = left_set.union(right_set).copied().collect();
            if candidate.is_empty() {
                continue;
            }

            let total_uops: i32 = port_usage
                .iter()
                .filter(|(set, _)| set.is_subset(&candidate))
                .map(|(_, n_uops)| *n_uops)
                .sum();

            limit = limit.max(total_uops as f64 / candidate.len() as f64);
        }
    }

    limit
}

pub fn compute_issue_limit(total_uops: i32, issue_width: i32) -> f64 {
    if issue_width <= 0 {
        return if total_uops > 0 { f64::INFINITY } else { 0.0 };
    }

    total_uops as f64 / issue_width as f64
}

pub fn compute_frontend_limits(
    instructions: &[AnalyticalInstruction],
    arch: &MicroArchConfig,
    alignment_offset: u32,
) -> FrontendLimits {
    FrontendLimits {
        decoder: compute_decoder_limit(instructions, arch),
        dsb: compute_dsb_limit(instructions, alignment_offset, arch),
        lsd: compute_lsd_limit(instructions, arch),
    }
}

pub fn compute_decoder_limit(
    instructions: &[AnalyticalInstruction],
    arch: &MicroArchConfig,
) -> Option<f64> {
    let instructions: Vec<&AnalyticalInstruction> = instructions
        .iter()
        .filter(|instr| !instr.macro_fused_with_prev)
        .collect();
    if instructions.is_empty() || arch.n_decoders == 0 {
        return None;
    }

    let mut first_instr_on_decoder: BTreeMap<u32, u32> = BTreeMap::new();
    let mut n_avail_simple_dec = 0u32;
    let mut cur_dec = arch.n_decoders.saturating_sub(1);
    let mut complex_per_round: BTreeMap<u32, u32> = BTreeMap::new();

    for round in 0..10_000u32 {
        complex_per_round.insert(round, 0);
        for (idx, instr) in instructions.iter().enumerate() {
            if instr.complex_decoder {
                cur_dec = 0;
                n_avail_simple_dec = instr.n_available_simple_decoders;
            } else if n_avail_simple_dec == 0
                || (cur_dec + 1 == arch.n_decoders.saturating_sub(1)
                    && instr.macro_fusible_with_next
                    && !arch.macro_fusible_instr_can_be_decoded_as_last_instr)
            {
                cur_dec = 0;
                n_avail_simple_dec = arch.n_decoders.saturating_sub(1);
            } else {
                cur_dec += 1;
                n_avail_simple_dec = n_avail_simple_dec.saturating_sub(1);
            }

            if instr.is_branch || instr.macro_fused_with_next {
                n_avail_simple_dec = 0;
            }

            if cur_dec == 0 {
                *complex_per_round.entry(round).or_default() += 1;
            }

            if idx == 0 {
                if let Some(first_round) = first_instr_on_decoder.get(&cur_dec).copied() {
                    if round == first_round {
                        return None;
                    }
                    let total: u32 = (first_round..round)
                        .map(|r| complex_per_round.get(&r).copied().unwrap_or(0))
                        .sum();
                    return Some(total as f64 / (round - first_round) as f64);
                }
                first_instr_on_decoder.insert(cur_dec, round);
            }
        }
    }

    None
}

pub fn compute_lsd_limit(
    instructions: &[AnalyticalInstruction],
    arch: &MicroArchConfig,
) -> Option<f64> {
    if !arch.lsd_enabled || arch.issue_width == 0 {
        return None;
    }
    if instructions.iter().any(|instr| !instr.can_be_used_by_lsd) {
        return None;
    }
    let n_uops: u32 = instructions
        .iter()
        .filter(|instr| !instr.macro_fused_with_prev)
        .map(|instr| instr.uops_mite + instr.uops_ms)
        .sum();
    if n_uops == 0 || n_uops > arch.idq_width {
        return None;
    }
    let unroll = lsd_unroll_count(arch.lsd_unrolling, n_uops);
    Some(((n_uops * unroll) as f64 / arch.issue_width as f64).ceil() / unroll as f64)
}

pub fn compute_dsb_limit(
    instructions: &[AnalyticalInstruction],
    alignment_offset: u32,
    arch: &MicroArchConfig,
) -> Option<f64> {
    if arch.dsb_width == 0 || instructions.is_empty() {
        return None;
    }
    let n_uops: u32 = instructions
        .iter()
        .filter(|instr| !instr.macro_fused_with_prev)
        .map(|instr| instr.uops_mite)
        .sum();
    let code_length: u32 = instructions
        .iter()
        .take(instructions.len() - 1)
        .map(|i| i.size)
        .sum();
    // Python parity: `facile.computeDSBLimit()` uses six DSB entries per
    // 32-byte block for this analytical limit, independent of DSB issue width.
    const DSB_ENTRIES_PER_BLOCK: f64 = 6.0;
    if (code_length + alignment_offset) / 32 == alignment_offset / 32 {
        Some((n_uops as f64 / DSB_ENTRIES_PER_BLOCK).ceil())
    } else {
        Some(n_uops as f64 / DSB_ENTRIES_PER_BLOCK)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnalyticalPrediction {
    pub throughput: f64,
    pub bottlenecks: Vec<String>,
}

pub fn compute_final_prediction(limits: &BTreeMap<String, Option<f64>>) -> AnalyticalPrediction {
    let throughput = limits
        .values()
        .filter_map(|value| *value)
        .fold(0.0, f64::max);
    let mut bottlenecks = Vec::new();
    if throughput.is_finite() && throughput > 0.0 {
        for (name, maybe_limit) in limits {
            if maybe_limit.is_some_and(|limit| limit >= 0.98 * throughput) {
                bottlenecks.push(match name.as_str() {
                    "predecoder" => "Predecoder".to_string(),
                    "decoder" => "Decoder".to_string(),
                    "dsb" => "DSB".to_string(),
                    "lsd" => "LSD".to_string(),
                    "issue" => "Issue".to_string(),
                    "ports" => "Ports".to_string(),
                    "dependencies" => "Dependencies".to_string(),
                    other => other.to_string(),
                });
            }
        }
    }
    bottlenecks.sort();
    AnalyticalPrediction {
        throughput,
        bottlenecks,
    }
}

#[derive(Clone, Debug)]
struct AnalyticalAbstractValueGenerator {
    init_policy: String,
    next_value: u64,
    init_value: (u64, i64),
    values: BTreeMap<String, (u64, i64)>,
    cur_instr_values: BTreeMap<String, (u64, i64)>,
}

fn parse_memory_operand_key(operand: &str) -> Option<(Option<String>, Option<String>, i32, i64)> {
    let rest = operand.strip_prefix("MEM:")?;
    let mut parts = rest.split(':');
    let base = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    let index = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    let scale = parts.next()?.parse().ok()?;
    let disp = parts.next()?.parse().ok()?;
    Some((base, index, scale, disp))
}

fn is_abstract_register_operand(operand: &str) -> bool {
    !is_memory_operand_key(operand)
        && !matches!(operand, "C" | "SPAZO")
        && (crate::x64::is_gp_reg(operand)
            || operand.starts_with("XMM")
            || operand.starts_with("YMM")
            || operand.starts_with("ZMM")
            || operand.starts_with('K'))
}

fn operand_lookup_key(operand: &str, abs_val_gen: &mut AnalyticalAbstractValueGenerator) -> String {
    if let Some((base, index, scale, disp)) = parse_memory_operand_key(operand) {
        let base = base.map(|reg| abs_val_gen.get_abstract_value_for_reg(&reg));
        let index = index.map(|reg| abs_val_gen.get_abstract_value_for_reg(&reg));
        return format!("MEMABS:{base:?}:{index:?}:{scale}:{disp}");
    }
    operand.to_string()
}

impl AnalyticalAbstractValueGenerator {
    fn new(init_policy: &str) -> Self {
        let mut gen = Self {
            init_policy: init_policy.to_string(),
            next_value: 0,
            init_value: (0, 0),
            values: BTreeMap::new(),
            cur_instr_values: BTreeMap::new(),
        };
        gen.init_value = gen.generate_fresh_abstract_value();
        if gen.init_policy == "stack" {
            let rsp = gen.generate_fresh_abstract_value();
            let rbp = gen.generate_fresh_abstract_value();
            gen.values.insert("RSP".to_string(), rsp);
            gen.values.insert("RBP".to_string(), rbp);
        }
        gen
    }

    fn get_abstract_value_for_reg(&mut self, reg: &str) -> (u64, i64) {
        let key = crate::x64::get_canonical_reg(reg);
        if !self.values.contains_key(&key) {
            let value = if self.init_policy == "diff" {
                self.generate_fresh_abstract_value()
            } else {
                self.init_value
            };
            self.values.insert(key.clone(), value);
        }
        self.values[&key]
    }

    fn set_abstract_value_for_cur_instr(
        &mut self,
        key: String,
        instr: &AnalyticalLatencyInstruction,
    ) {
        let value = self.compute_abstract_value(instr);
        self.cur_instr_values.insert(key, value);
    }

    fn finish_cur_instr(&mut self) {
        self.values.append(&mut self.cur_instr_values);
    }

    fn generate_fresh_abstract_value(&mut self) -> (u64, i64) {
        let value = (self.next_value, 0);
        self.next_value += 1;
        value
    }

    fn compute_abstract_value(&mut self, instr: &AnalyticalLatencyInstruction) -> (u64, i64) {
        if let Some(first_reg) = instr.abstract_value_input_operands.first() {
            let (base, offset) = self.get_abstract_value_for_reg(first_reg);
            if instr.instr_str.contains("MOV") && !instr.instr_str.contains("CMOV") {
                return (base, offset);
            }
            if instr.instr_str.contains("ADD") {
                if let Some(imm) = instr.immediate {
                    return (base, offset + imm);
                }
            }
            if instr.instr_str.contains("SUB") {
                if let Some(imm) = instr.immediate {
                    return (base, offset - imm);
                }
            }
            if instr.instr_str.contains("INC") {
                return (base, offset + 1);
            }
            if instr.instr_str.contains("DEC") {
                return (base, offset - 1);
            }
        }
        self.generate_fresh_abstract_value()
    }
}

pub fn generate_latency_graph(
    instructions: &[AnalyticalLatencyInstruction],
    fast_pointer_chasing: bool,
    init_policy: &str,
) -> LatencyGraph {
    let prev_write_for_move = python_prev_write_for_move(instructions);
    let mut prev_write: BTreeMap<String, (usize, String, bool, i32)> = BTreeMap::new();
    let mut abs_val_gen = AnalyticalAbstractValueGenerator::new(init_policy);

    let process_outputs =
        |idx: usize,
         instr: &AnalyticalLatencyInstruction,
         iteration: i32,
         prev_write: &mut BTreeMap<String, (usize, String, bool, i32)>,
         rsp_implicitly_changed: &mut bool,
         abs_val_gen: &mut AnalyticalAbstractValueGenerator| {
            let fast_ptr_chasing = analytical_fast_ptr_chasing(
                instructions,
                &prev_write_for_move,
                &*prev_write,
                instr,
                fast_pointer_chasing,
            );
            // Python parity: `facile.generateLatencyGraph()` keeps
            // `RSPImplicitlyChanged` while processing outputs. Implicit stack
            // changes (PUSH/POP/CALL/RET) make the next explicit RSP self-edge
            // one cycle longer; any explicit RSP input/output clears it.
            if instr.implicit_rsp_change != 0 {
                *rsp_implicitly_changed = true;
            } else if instr.non_implicit_input_operands.contains("RSP")
                || instr.output_operands.iter().any(|output| output == "RSP")
            {
                *rsp_implicitly_changed = false;
            }
            for output in &instr.output_operands {
                let key = operand_lookup_key(output, abs_val_gen);
                prev_write.insert(key, (idx, output.clone(), fast_ptr_chasing, iteration));
                if is_abstract_register_operand(output) {
                    abs_val_gen.set_abstract_value_for_cur_instr(output.clone(), instr);
                }
            }
            abs_val_gen.finish_cur_instr();
        };

    let mut rsp_implicitly_changed = false;

    // Python parity: `facile.generateLatencyGraph()` primes `prevWriteToKey`
    // by processing `instructions * 2` before adding graph edges.
    for _ in 0..2 {
        for (idx, instr) in instructions.iter().enumerate() {
            process_outputs(
                idx,
                instr,
                0,
                &mut prev_write,
                &mut rsp_implicitly_changed,
                &mut abs_val_gen,
            );
        }
    }

    let mut nodes_for_instr = Vec::with_capacity(instructions.len());
    let mut edges_for_node: BTreeMap<String, Vec<LatencyGraphEdge>> = BTreeMap::new();

    for (idx, instr) in instructions.iter().enumerate() {
        let nodes: Vec<String> = instr
            .input_operands
            .iter()
            .map(|operand| format!("i{idx}:{operand}"))
            .collect();
        nodes_for_instr.push(nodes);

        for input in &instr.input_operands {
            let input_key = operand_lookup_key(input, &mut abs_val_gen);
            let Some((prev_idx, prev_output, fast_ptr_chasing, prev_it)) =
                prev_write.get(&input_key).cloned()
            else {
                continue;
            };
            let prev_instr = &instructions[prev_idx];
            for prev_input in &prev_instr.input_operands {
                let latency = if prev_instr.may_be_eliminated {
                    Some(0)
                } else if !is_memory_operand_key(prev_input) && is_memory_operand_key(input) {
                    // Python parity: `facile.generateLatencyGraph()` uses a
                    // zero edge when a previous non-memory input contributes to
                    // a later memory operand (`not MemOperand -> MemOperand`).
                    // This keeps store-address inputs from adding data latency
                    // to a later load from the same abstract address.
                    Some(0)
                } else {
                    prev_instr
                        .latencies
                        .get(&(prev_input.clone(), prev_output.clone()))
                        .copied()
                        .filter(|lat| *lat > 0)
                        .map(|lat| {
                            if fast_ptr_chasing
                                && prev_instr
                                    .mem_addr_latency_pairs
                                    .contains(&(prev_input.clone(), prev_output.clone()))
                                && !prev_instr.input_mem_operands.is_empty()
                            {
                                lat - 1
                            } else if rsp_implicitly_changed
                                && prev_idx == idx
                                && instr.non_implicit_input_operands.contains(prev_input)
                                && prev_input == "RSP"
                            {
                                // Python parity: when `RSPImplicitlyChanged`
                                // is set, an explicit non-stack RSP input on
                                // the same instruction gets one extra cycle.
                                lat + 1
                            } else {
                                lat
                            }
                        })
                };
                let Some(latency) = latency else {
                    continue;
                };
                let source = format!("i{prev_idx}:{prev_input}");
                let target = format!("i{idx}:{input}");
                let time = if prev_it != 0 { 0 } else { 1 };
                edges_for_node
                    .entry(source.clone())
                    .or_default()
                    .push(LatencyGraphEdge {
                        source,
                        target,
                        cost: latency,
                        time,
                    });
            }
        }

        process_outputs(
            idx,
            instr,
            1,
            &mut prev_write,
            &mut rsp_implicitly_changed,
            &mut abs_val_gen,
        );
    }

    LatencyGraph {
        nodes_for_instr,
        edges_for_node,
    }
}

fn analytical_fast_ptr_chasing(
    instructions: &[AnalyticalLatencyInstruction],
    prev_write_for_move: &BTreeMap<usize, Option<usize>>,
    prev_write: &BTreeMap<String, (usize, String, bool, i32)>,
    instr: &AnalyticalLatencyInstruction,
    fast_pointer_chasing: bool,
) -> bool {
    let Some(mem) = instr.input_mem_operands.first() else {
        return false;
    };
    if !fast_pointer_chasing || mem.disp < 0 || mem.disp >= 2048 {
        return false;
    }
    let Some(base) = &mem.base else {
        return false;
    };
    let Some((base_idx, _, _, _)) = prev_write.get(base) else {
        return false;
    };
    let Some((base_idx, base_renamed_by_32_bit_move)) =
        resolve_python_non_eliminated_move_writer(instructions, prev_write_for_move, *base_idx)
    else {
        return false;
    };
    if base_renamed_by_32_bit_move {
        return false;
    }
    let base_instr = &instructions[base_idx];
    if !matches!(
        base_instr.instr_str.as_str(),
        "MOV (R64, M64)"
            | "MOV (RAX, M64)"
            | "MOV (R32, M32)"
            | "MOV (EAX, M32)"
            | "MOVSXD (R64, M32)"
            | "POP (R64)"
    ) {
        return false;
    }
    mem.index.as_ref().is_none_or(|index| {
        prev_write.get(index).is_some_and(|(index_idx, _, _, _)| {
            resolve_python_non_eliminated_move_writer(instructions, prev_write_for_move, *index_idx)
                .is_some_and(|(resolved_idx, _)| instructions[resolved_idx].uops == 0)
        })
    })
}

fn resolve_python_non_eliminated_move_writer(
    instructions: &[AnalyticalLatencyInstruction],
    prev_write_for_move: &BTreeMap<usize, Option<usize>>,
    mut idx: usize,
) -> Option<(usize, bool)> {
    // Python parity: `facile.generateLatencyGraph()` follows
    // `prevNonEliminatedWriteForMove` for eliminated MOV producers and tracks
    // whether the path contains a 32-bit eliminated move.
    let mut seen = BTreeSet::new();
    let mut renamed_by_32_bit_move = false;
    loop {
        if !seen.insert(idx) {
            return None;
        }
        let instr = &instructions[idx];
        if !instr.may_be_eliminated {
            return Some((idx, renamed_by_32_bit_move));
        }
        if instr.eliminated_move_output_is_32_bit {
            renamed_by_32_bit_move = true;
        }
        idx = (*prev_write_for_move.get(&idx)?)?;
    }
}

fn python_prev_write_for_move(
    instructions: &[AnalyticalLatencyInstruction],
) -> BTreeMap<usize, Option<usize>> {
    let mut prev_write_to_reg = BTreeMap::new();
    let mut prev_write_for_move = BTreeMap::new();
    for _ in 0..2 {
        for (idx, instr) in instructions.iter().enumerate() {
            if instr.may_be_eliminated {
                let prev = instr
                    .eliminated_move_input
                    .as_ref()
                    .and_then(|input| prev_write_to_reg.get(input).copied());
                prev_write_for_move.insert(idx, prev);
            }
            for output in &instr.output_operands {
                prev_write_to_reg.insert(output.clone(), idx);
            }
        }
    }
    prev_write_for_move
}

pub fn compute_maximum_latency_for_graph(graph: &LatencyGraph) -> MaximumLatencyResult {
    let components = find_strongly_connected_components(graph);
    let mut max_cycle_ratio = 0.0;
    let mut edges_on_max_cycle = Vec::new();

    for component in &components {
        let component_set: BTreeSet<String> = component.iter().cloned().collect();
        let edges: Vec<LatencyGraphEdge> = component
            .iter()
            .flat_map(|node| graph.edges_for_node.get(node).into_iter().flatten())
            .filter(|edge| component_set.contains(&edge.target))
            .cloned()
            .collect();
        if edges.is_empty() {
            continue;
        }
        let (ratio, cycle_edges) = maximum_cycle_ratio(component, &edges);
        if ratio > max_cycle_ratio {
            max_cycle_ratio = ratio;
            edges_on_max_cycle = cycle_edges;
        }
    }

    MaximumLatencyResult {
        max_cycle_ratio,
        edges_on_max_cycle,
        strongly_connected_components: components,
    }
}

fn is_memory_operand_key(operand: &str) -> bool {
    operand.starts_with("MEM:")
}

fn find_strongly_connected_components(graph: &LatencyGraph) -> Vec<Vec<String>> {
    struct Tarjan<'a> {
        graph: &'a LatencyGraph,
        index: usize,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        indices: BTreeMap<String, usize>,
        lowlinks: BTreeMap<String, usize>,
        components: Vec<Vec<String>>,
    }

    impl<'a> Tarjan<'a> {
        fn strong_connect(&mut self, node: String) {
            let idx = self.index;
            self.index += 1;
            self.indices.insert(node.clone(), idx);
            self.lowlinks.insert(node.clone(), idx);
            self.stack.push(node.clone());
            self.on_stack.insert(node.clone());

            let edges = self
                .graph
                .edges_for_node
                .get(&node)
                .cloned()
                .unwrap_or_default();
            for edge in edges {
                let target = edge.target;
                if !self.indices.contains_key(&target) {
                    self.strong_connect(target.clone());
                    let low_node = self.lowlinks[&node].min(self.lowlinks[&target]);
                    self.lowlinks.insert(node.clone(), low_node);
                } else if self.on_stack.contains(&target) {
                    let low_node = self.lowlinks[&node].min(self.indices[&target]);
                    self.lowlinks.insert(node.clone(), low_node);
                }
            }

            if self.lowlinks[&node] == self.indices[&node] {
                let mut component = Vec::new();
                while let Some(top) = self.stack.pop() {
                    self.on_stack.remove(&top);
                    component.push(top.clone());
                    if top == node {
                        break;
                    }
                }
                self.components.push(component);
            }
        }
    }

    let mut nodes = BTreeSet::new();
    for node_list in &graph.nodes_for_instr {
        nodes.extend(node_list.iter().cloned());
    }
    for (source, edges) in &graph.edges_for_node {
        nodes.insert(source.clone());
        for edge in edges {
            nodes.insert(edge.target.clone());
        }
    }

    let mut tarjan = Tarjan {
        graph,
        index: 0,
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        indices: BTreeMap::new(),
        lowlinks: BTreeMap::new(),
        components: Vec::new(),
    };

    for node in nodes {
        if !tarjan.indices.contains_key(&node) {
            tarjan.strong_connect(node);
        }
    }

    tarjan.components
}

fn maximum_cycle_ratio(
    nodes: &[String],
    edges: &[LatencyGraphEdge],
) -> (f64, Vec<LatencyGraphEdge>) {
    // Port of the Python VAL-based maximumCycleRatio implementation in facile.py.
    // This avoids enumerating simple cycles, which is exponential on dense dependency graphs.
    let node_index: BTreeMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.as_str(), index))
        .collect();
    let indexed_edges: Vec<&LatencyGraphEdge> = edges
        .iter()
        .filter(|edge| {
            node_index.contains_key(edge.source.as_str())
                && node_index.contains_key(edge.target.as_str())
        })
        .collect();
    if indexed_edges.is_empty() {
        return (0.0, Vec::new());
    }
    #[cfg(debug_assertions)]
    debug_assert!(
        !has_positive_cost_zero_time_cycle(nodes, &indexed_edges),
        "maximum_cycle_ratio assumes positive-cost zero-time cycles were removed before VAL"
    );

    let mut distance = vec![i64::MAX as f64; nodes.len()];
    let mut predecessor: Vec<Option<usize>> = vec![None; nodes.len()];
    for (edge_index, edge) in indexed_edges.iter().enumerate() {
        let source_index = node_index[edge.source.as_str()];
        let edge_cost = -(edge.cost as f64);
        if edge_cost < distance[source_index] {
            distance[source_index] = edge_cost;
            predecessor[source_index] = Some(edge_index);
        }
    }

    fn find_ratio(
        node_index: &BTreeMap<&str, usize>,
        indexed_edges: &[&LatencyGraphEdge],
        predecessor: &[Option<usize>],
        mut ratio: f64,
        node_count: usize,
    ) -> (f64, Option<usize>) {
        let mut visited = vec![None; node_count];
        let mut handle = None;

        for start_index in 0..node_count {
            if visited[start_index].is_some() {
                continue;
            }

            let mut node = start_index;
            loop {
                visited[node] = Some(start_index);
                let Some(edge_index) = predecessor[node] else {
                    break;
                };
                node = node_index[indexed_edges[edge_index].target.as_str()];
                if visited[node].is_some() {
                    break;
                }
            }

            if visited[node] != Some(start_index) {
                continue;
            }

            let cycle_start = node;
            let mut cycle_cost = 0;
            let mut cycle_time = 0;
            while let Some(edge_index) = predecessor[node] {
                let edge = indexed_edges[edge_index];
                cycle_cost -= edge.cost;
                cycle_time += edge.time;
                node = node_index[edge.target.as_str()];
                if node == cycle_start {
                    break;
                }
            }

            if cycle_time > 0 {
                let candidate = cycle_cost as f64 / cycle_time as f64;
                if ratio > candidate {
                    ratio = candidate;
                    handle = Some(node);
                }
            }
        }

        (ratio, handle)
    }

    let eps = 0.01;
    let initial_ratio = i64::MAX as f64;
    let mut ratio = initial_ratio;
    let mut edges_on_max_cycle = Vec::new();

    loop {
        let (next_ratio, handle) = find_ratio(
            &node_index,
            &indexed_edges,
            &predecessor,
            ratio,
            nodes.len(),
        );
        ratio = next_ratio;

        if let Some(handle) = handle {
            edges_on_max_cycle.clear();
            let mut node = handle;
            loop {
                let Some(edge_index) = predecessor[node] else {
                    edges_on_max_cycle.clear();
                    break;
                };
                let edge = indexed_edges[edge_index];
                edges_on_max_cycle.push(edge.clone());
                node = node_index[edge.target.as_str()];
                if node == handle {
                    break;
                }
            }
        }

        let mut changed = false;
        for (edge_index, edge) in indexed_edges.iter().enumerate() {
            let source_index = node_index[edge.source.as_str()];
            let target_index = node_index[edge.target.as_str()];
            let candidate = distance[target_index] - edge.cost as f64 - ratio * edge.time as f64;
            if distance[source_index] > candidate + eps {
                distance[source_index] = candidate;
                predecessor[source_index] = Some(edge_index);
                changed = true;
            }
        }

        if !changed {
            if ratio == initial_ratio {
                return (0.0, Vec::new());
            }
            return (-ratio, edges_on_max_cycle);
        }
    }
}

#[cfg(debug_assertions)]
fn has_positive_cost_zero_time_cycle(nodes: &[String], edges: &[&LatencyGraphEdge]) -> bool {
    let zero_time_edges: Vec<LatencyGraphEdge> = edges
        .iter()
        .filter(|edge| edge.time == 0)
        .map(|edge| (*edge).clone())
        .collect();
    if zero_time_edges.is_empty() {
        return false;
    }

    let mut edges_for_node: BTreeMap<String, Vec<LatencyGraphEdge>> = BTreeMap::new();
    for edge in zero_time_edges {
        edges_for_node
            .entry(edge.source.clone())
            .or_default()
            .push(edge);
    }
    let graph = LatencyGraph {
        nodes_for_instr: vec![nodes.to_vec()],
        edges_for_node,
    };

    find_strongly_connected_components(&graph)
        .into_iter()
        .any(|component| {
            let component_set: BTreeSet<String> = component.iter().cloned().collect();
            graph.edges_for_node.values().flatten().any(|edge| {
                edge.cost > 0
                    && component_set.contains(&edge.source)
                    && component_set.contains(&edge.target)
                    && (component.len() > 1 || edge.source == edge.target)
            })
        })
}

fn lsd_unroll_count(entries: &[LsdUnrollEntry], n_uops: u32) -> u32 {
    entries
        .iter()
        .find(|entry| entry.nuops == n_uops)
        .map(|entry| entry.unroll)
        .unwrap_or(1)
}

fn normalize_port_set(ports: &str) -> BTreeSet<char> {
    ports.chars().filter(|ch| !ch.is_whitespace()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_graph_mirrors_python_non_mem_to_mem_zero_edge() {
        let push = AnalyticalLatencyInstruction {
            input_operands: vec!["RBP".to_string(), "RSP".to_string()],
            output_operands: vec!["MEM:RSP::0:0".to_string()],
            latencies: BTreeMap::from([
                (("RBP".to_string(), "MEM:RSP::0:0".to_string()), 2),
                (("RSP".to_string(), "MEM:RSP::0:0".to_string()), 11),
            ]),
            ..Default::default()
        };
        let pop = AnalyticalLatencyInstruction {
            input_operands: vec!["RSP".to_string(), "MEM:RSP::0:0".to_string()],
            output_operands: vec!["RBP".to_string()],
            latencies: BTreeMap::from([
                (("MEM:RSP::0:0".to_string(), "RBP".to_string()), 2),
                (("RSP".to_string(), "RBP".to_string()), 5),
            ]),
            ..Default::default()
        };

        let graph = generate_latency_graph(&[push, pop], false, "diff");
        let mem_edges = graph.edges_for_node.get("i0:RBP").unwrap();
        assert!(mem_edges
            .iter()
            .any(|edge| { edge.target == "i1:MEM:RSP::0:0" && edge.cost == 0 && edge.time == 0 }));
        assert_eq!(
            compute_maximum_latency_for_graph(&graph).max_cycle_ratio,
            2.0
        );
    }

    #[test]
    fn latency_graph_mirrors_python_rsp_implicitly_changed_extra_self_edge() {
        let add_rsp = AnalyticalLatencyInstruction {
            instr_str: "ADD (R64, I32)".to_string(),
            input_operands: vec!["RSP".to_string()],
            output_operands: vec!["RSP".to_string()],
            non_implicit_input_operands: BTreeSet::from(["RSP".to_string()]),
            latencies: BTreeMap::from([(("RSP".to_string(), "RSP".to_string()), 1)]),
            ..Default::default()
        };
        let pop = AnalyticalLatencyInstruction {
            instr_str: "POP (R64)".to_string(),
            implicit_rsp_change: 8,
            input_operands: vec!["RSP".to_string(), "MEM:RSP::1:0".to_string()],
            output_operands: vec!["RBX".to_string()],
            latencies: BTreeMap::from([
                (("RSP".to_string(), "RBX".to_string()), 5),
                (("MEM:RSP::1:0".to_string(), "RBX".to_string()), 2),
            ]),
            ..Default::default()
        };

        let graph = generate_latency_graph(&[add_rsp, pop], false, "diff");
        let rsp_edges = graph.edges_for_node.get("i0:RSP").unwrap();
        assert!(rsp_edges
            .iter()
            .any(|edge| edge.target == "i0:RSP" && edge.cost == 2 && edge.time == 1));
        assert_eq!(
            compute_maximum_latency_for_graph(&graph).max_cycle_ratio,
            2.0
        );
    }

    #[test]
    fn latency_graph_mirrors_python_fast_pointer_chasing_reduction() {
        let load_ptr = AnalyticalLatencyInstruction {
            instr_str: "MOV (R64, M64)".to_string(),
            uops: 1,
            input_operands: vec!["RAX".to_string(), "MEM:RAX::1:0".to_string()],
            output_operands: vec!["RAX".to_string()],
            input_mem_operands: vec![AnalyticalMemOperand {
                base: Some("RAX".to_string()),
                index: None,
                disp: 0,
            }],
            mem_addr_operands: vec!["RAX".to_string()],
            latencies: BTreeMap::from([
                (("RAX".to_string(), "RAX".to_string()), 5),
                (("MEM:RAX::1:0".to_string(), "RAX".to_string()), 2),
            ]),
            ..Default::default()
        };
        let load_value = AnalyticalLatencyInstruction {
            instr_str: "MOV (R32, M32)".to_string(),
            uops: 1,
            input_operands: vec!["RAX".to_string(), "MEM:RAX::1:8".to_string()],
            output_operands: vec!["RAX".to_string()],
            input_mem_operands: vec![AnalyticalMemOperand {
                base: Some("RAX".to_string()),
                index: None,
                disp: 8,
            }],
            mem_addr_operands: vec!["RAX".to_string()],
            mem_addr_latency_pairs: BTreeSet::from([("RAX".to_string(), "RAX".to_string())]),
            latencies: BTreeMap::from([
                (("RAX".to_string(), "RAX".to_string()), 5),
                (("MEM:RAX::1:8".to_string(), "RAX".to_string()), 2),
            ]),
            ..Default::default()
        };
        let shr = AnalyticalLatencyInstruction {
            instr_str: "SHR (R32, I8)".to_string(),
            uops: 1,
            input_operands: vec!["RAX".to_string()],
            output_operands: vec!["RAX".to_string()],
            latencies: BTreeMap::from([(("RAX".to_string(), "RAX".to_string()), 1)]),
            ..Default::default()
        };

        let graph = generate_latency_graph(&[load_ptr, load_value, shr], true, "diff");
        let addr_edges = graph.edges_for_node.get("i1:RAX").unwrap();
        assert!(addr_edges
            .iter()
            .any(|edge| edge.target == "i2:RAX" && edge.cost == 4 && edge.time == 0));
    }

    #[test]
    fn fast_pointer_chasing_follows_python_eliminated_move_chain() {
        let load_ptr = AnalyticalLatencyInstruction {
            instr_str: "MOV (R64, M64)".to_string(),
            uops: 1,
            input_operands: vec!["RAX".to_string(), "MEM:RAX::1:0".to_string()],
            output_operands: vec!["RAX".to_string()],
            input_mem_operands: vec![AnalyticalMemOperand {
                base: Some("RAX".to_string()),
                index: None,
                disp: 0,
            }],
            mem_addr_latency_pairs: BTreeSet::from([("RAX".to_string(), "RAX".to_string())]),
            latencies: BTreeMap::from([(("RAX".to_string(), "RAX".to_string()), 5)]),
            ..Default::default()
        };
        let eliminated_mov64 = AnalyticalLatencyInstruction {
            instr_str: "MOV (R64, R64)".to_string(),
            input_operands: vec!["RAX".to_string()],
            output_operands: vec!["RBX".to_string()],
            may_be_eliminated: true,
            eliminated_move_input: Some("RAX".to_string()),
            ..Default::default()
        };
        let load_value = AnalyticalLatencyInstruction {
            instr_str: "MOV (R32, M32)".to_string(),
            uops: 1,
            input_operands: vec!["RBX".to_string(), "MEM:RBX::1:8".to_string()],
            output_operands: vec!["RCX".to_string()],
            input_mem_operands: vec![AnalyticalMemOperand {
                base: Some("RBX".to_string()),
                index: None,
                disp: 8,
            }],
            mem_addr_latency_pairs: BTreeSet::from([("RBX".to_string(), "RCX".to_string())]),
            latencies: BTreeMap::from([(("RBX".to_string(), "RCX".to_string()), 5)]),
            ..Default::default()
        };
        let use_value = AnalyticalLatencyInstruction {
            input_operands: vec!["RCX".to_string()],
            output_operands: vec!["RCX".to_string()],
            latencies: BTreeMap::from([(("RCX".to_string(), "RCX".to_string()), 1)]),
            ..Default::default()
        };

        let graph = generate_latency_graph(
            &[
                load_ptr.clone(),
                eliminated_mov64,
                load_value.clone(),
                use_value.clone(),
            ],
            true,
            "diff",
        );
        assert!(graph
            .edges_for_node
            .get("i2:RBX")
            .unwrap()
            .iter()
            .any(|edge| edge.target == "i3:RCX" && edge.cost == 4));

        let eliminated_mov32 = AnalyticalLatencyInstruction {
            instr_str: "MOV (R32, R32)".to_string(),
            input_operands: vec!["RAX".to_string()],
            output_operands: vec!["RBX".to_string()],
            may_be_eliminated: true,
            eliminated_move_input: Some("RAX".to_string()),
            eliminated_move_output_is_32_bit: true,
            ..Default::default()
        };
        let graph = generate_latency_graph(
            &[load_ptr, eliminated_mov32, load_value, use_value],
            true,
            "diff",
        );
        assert!(graph
            .edges_for_node
            .get("i2:RBX")
            .unwrap()
            .iter()
            .any(|edge| edge.target == "i3:RCX" && edge.cost == 5));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(
        expected = "maximum_cycle_ratio assumes positive-cost zero-time cycles were removed before VAL"
    )]
    fn maximum_cycle_ratio_debug_asserts_positive_cost_zero_time_cycle() {
        let nodes = vec!["n0".to_string()];
        let edges = vec![LatencyGraphEdge {
            source: "n0".to_string(),
            target: "n0".to_string(),
            cost: 1,
            time: 0,
        }];

        let _ = maximum_cycle_ratio(&nodes, &edges);
    }

    #[test]
    fn maximum_latency_dense_dependency_graph_returns_without_enumerating_simple_cycles() {
        let nodes = (0..11).map(|idx| format!("n{idx}")).collect::<Vec<_>>();
        let mut graph = LatencyGraph {
            nodes_for_instr: vec![nodes.clone()],
            edges_for_node: BTreeMap::new(),
        };

        for source in &nodes {
            for target in &nodes {
                if source == target {
                    continue;
                }
                graph
                    .edges_for_node
                    .entry(source.clone())
                    .or_default()
                    .push(LatencyGraphEdge {
                        source: source.clone(),
                        target: target.clone(),
                        cost: 2,
                        time: 1,
                    });
            }
        }

        assert_eq!(
            compute_maximum_latency_for_graph(&graph).max_cycle_ratio,
            2.0
        );
    }
}
