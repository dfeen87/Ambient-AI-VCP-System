// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use std::collections::HashSet;
use trust_governance::{evaluate_byzantine_quorum, ByzantineQuorumParams, DependencyGraph};

// Enumerate actual Byzantine sets and quorum pairs, without using the inequality
// implemented by evaluate_byzantine_quorum. Honest-only signers must also be
// numerous enough to form a quorum when both fault classes withhold.
fn feasible_thresholds(n: usize, c: usize, f: usize) -> Vec<usize> {
    let masks = 1usize << n;
    (1..=n.saturating_sub(c + f))
        .filter(|&q| {
            (0..masks)
                .filter(|b| b.count_ones() as usize == c)
                .all(|b| {
                    (0..masks)
                        .filter(|x| x.count_ones() as usize == q)
                        .all(|x| {
                            (0..masks)
                                .filter(|y| y.count_ones() as usize == q)
                                .all(|y| (x & y & !b) != 0)
                        })
                })
        })
        .collect()
}

#[test]
fn exhaustive_small_quorums_match_reference() {
    for n in 1..=6 {
        for c in 0..=n {
            for f in 0..=n - c {
                let reference = feasible_thresholds(n, c, f);
                let actual = evaluate_byzantine_quorum(ByzantineQuorumParams { n, c, f });
                assert_eq!(actual.is_ok(), !reference.is_empty(), "n={n}, c={c}, f={f}");
                if let Ok(actual) = actual {
                    assert_eq!(
                        Some(&actual.q_star),
                        reference.last(),
                        "n={n}, c={c}, f={f}"
                    );
                }
            }
        }
    }
}

// Directly propagate compromise from failed dependencies to dependent entities.
// This deliberately does not call DependencyGraph closure or its cut routine.
fn compromised(edges: &[(usize, usize)], initial: usize) -> usize {
    let mut hit = initial;
    loop {
        let before = hit;
        for &(entity, dependency) in edges {
            if hit & (1 << dependency) != 0 {
                hit |= 1 << entity;
            }
        }
        if before == hit {
            return hit;
        }
    }
}

#[test]
fn exhaustive_small_dependency_cuts_match_reference() {
    let names = ["a", "b", "c"];
    let possible: Vec<_> = (0..3).flat_map(|a| (0..3).map(move |b| (a, b))).collect();
    for graph_mask in 0usize..(1 << possible.len()) {
        let edges: Vec<_> = possible
            .iter()
            .enumerate()
            .filter(|(i, _)| graph_mask & (1 << i) != 0)
            .map(|(_, e)| *e)
            .collect();
        let mut graph = DependencyGraph::new();
        for &(entity, dep) in &edges {
            graph.add_dependency(names[entity], names[dep]);
        }
        let roots: HashSet<&str> = names.into_iter().collect();
        for prior_mask in 0usize..8 {
            let prior: HashSet<&str> = (0..3)
                .filter(|i| prior_mask & (1 << i) != 0)
                .map(|i| names[i])
                .collect();
            let expected = (0usize..8)
                .filter(|added| added & prior_mask == 0)
                .filter(|added| compromised(&edges, prior_mask | added) & 0b011 == 0b011)
                .map(|added| added.count_ones() as usize)
                .min();
            let got = graph
                .minimum_initiating_root_cut(&[&["a", "b"]], &prior, Some(&roots))
                .unwrap();
            assert_eq!(
                got.as_ref().map(|(cost, _)| *cost),
                expected,
                "graph={graph_mask}, prior={prior_mask}"
            );
            if let Some((cost, witness)) = got {
                let mask: usize = names
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| witness.contains(**n))
                    .fold(0, |m, (i, _)| m | (1 << i));
                assert_eq!(mask.count_ones() as usize, cost);
                assert_eq!(mask & prior_mask, 0);
                assert_eq!(compromised(&edges, prior_mask | mask) & 0b011, 0b011);
            }
        }
    }
}
