use petgraph::visit::{IntoNeighbors, IntoNodeIdentifiers, NodeIndexable};

/// [`petgraph::algo::tarjan_scc`] with the same output, components in reverse topological order.
/// It keeps its own stack, since petgraph recurses once per node along a path and overflows the
/// call stack on a long chain.
pub fn tarjan_scc<G>(g: G) -> Vec<Vec<G::NodeId>>
where
  G: IntoNodeIdentifiers + IntoNeighbors + NodeIndexable,
{
  // Pearce's algorithm, run as petgraph runs it. A rank of `0` marks a node not visited yet, and a
  // node in a finished component ranks above every visit index.
  let mut rank = vec![0; g.node_bound()];
  let mut next_index = 1;
  let mut component_rank = usize::MAX;
  let mut pending = vec![];
  let mut sccs = vec![];
  // A node being visited, its index, its neighbors left to visit, and whether it still roots its
  // component.
  let mut stack = vec![];
  for node in g.node_identifiers() {
    let node_index = g.to_index(node);
    if rank[node_index] != 0 {
      continue;
    }
    rank[node_index] = next_index;
    next_index += 1;
    stack.push((node, node_index, g.neighbors(node), true));
    while let Some((v, v_index, neighbors, is_root)) = stack.last_mut() {
      let (v, v_index) = (*v, *v_index);
      if let Some(w) = neighbors.next() {
        let w_index = g.to_index(w);
        let w_rank = rank[w_index];
        if w_rank == 0 {
          rank[w_index] = next_index;
          next_index += 1;
          stack.push((w, w_index, g.neighbors(w), true));
        } else if w_rank < rank[v_index] {
          rank[v_index] = w_rank;
          *is_root = false;
        }
        continue;
      }
      let is_root = *is_root;
      stack.pop();
      if is_root {
        let v_rank = rank[v_index];
        let mut index_adjustment = 1;
        let start = pending
          .iter()
          .rposition(|&w| {
            let w_index = g.to_index(w);
            if v_rank > rank[w_index] {
              return true;
            }
            rank[w_index] = component_rank;
            index_adjustment += 1;
            false
          })
          .map_or(0, |position| position + 1);
        rank[v_index] = component_rank;
        pending.push(v);
        sccs.push(pending.split_off(start));
        next_index -= index_adjustment;
        component_rank -= 1;
      } else {
        pending.push(v);
      }
      if let Some((_, parent_index, _, parent_is_root)) = stack.last_mut()
        && rank[v_index] < rank[*parent_index]
      {
        rank[*parent_index] = rank[v_index];
        *parent_is_root = false;
      }
    }
  }
  sccs
}

#[cfg(test)]
mod tests {
  use petgraph::prelude::DiGraphMap;

  #[test]
  fn same_output_as_petgraph() {
    // A fixed xorshift seed, so every run checks the same graphs.
    let mut state = 0x9e37_79b9_u32;
    let mut random = |bound: u32| {
      state ^= state << 13;
      state ^= state >> 17;
      state ^= state << 5;
      state % bound
    };
    for _ in 0..20_000 {
      let node_count = random(10) + 1;
      let mut graph = DiGraphMap::<u32, ()>::new();
      // Edges first, so nodes come in a random order, then the nodes without edges.
      for _ in 0..random(node_count * 3) {
        graph.add_edge(random(node_count), random(node_count), ());
      }
      for node in 0..node_count {
        graph.add_node(node);
      }
      assert_eq!(super::tarjan_scc(&graph), petgraph::algo::tarjan_scc(&graph));
    }
  }
}
