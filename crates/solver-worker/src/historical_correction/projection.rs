//! Source-default LCIA projection for an explicitly admitted historical operator.
//! This does not select providers, change the historical A matrix, admit sources or authorize writes.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direction {
    Input,
    Output,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FlowKey {
    pub id: String,
    pub version: String,
    pub direction: Direction,
}
#[derive(Debug, Clone)]
pub struct Exchange {
    pub flow: FlowKey,
    pub process_index: usize,
    pub normalized_amount: f64,
}
#[derive(Debug, Clone)]
pub struct Factor {
    pub flow: FlowKey,
    pub value: f64,
    pub location: Location,
}
#[derive(Debug, Clone)]
pub enum Location {
    Absent,
    Text(String),
    Other,
}
#[derive(Debug, Clone)]
pub struct Method {
    pub index: usize,
    pub factors: Vec<Factor>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Triplet {
    pub row: usize,
    pub col: usize,
    pub value: f64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Projection {
    pub flows: Vec<FlowKey>,
    pub biosphere: Vec<Triplet>,
    pub characterization: Vec<Triplet>,
    pub unmatched_axis_methods: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidDimensions,
    InvalidIndex,
    InvalidIdentity,
    NonFinite,
    MethodInventory,
    AmbiguousDefault,
}

fn is_default(location: &Location) -> bool {
    match location {
        Location::Absent => true,
        Location::Text(v) => v.trim().is_empty() || v == "GLO",
        Location::Other => false,
    }
}
fn checked_add(
    map: &mut BTreeMap<(usize, usize), f64>,
    key: (usize, usize),
    value: f64,
) -> Result<(), Error> {
    let next = map.get(&key).copied().unwrap_or(0.0) + value;
    if !next.is_finite() {
        return Err(Error::NonFinite);
    }
    map.insert(key, next);
    Ok(())
}
fn triplets(map: BTreeMap<(usize, usize), f64>) -> Vec<Triplet> {
    map.into_iter()
        .filter_map(|((row, col), value)| (value != 0.0).then_some(Triplet { row, col, value }))
        .collect()
}

/// Input identities must already be bound to the original admitted documents.
/// Match every factor by exact version and direction. A regional alternative is never a second default.
/// No coefficient cutoff, geographic choice, changed direction or provider policy is introduced.
pub fn project(
    process_count: usize,
    impact_count: usize,
    exchanges: &[Exchange],
    methods: &[Method],
) -> Result<Projection, Error> {
    if process_count == 0 || impact_count == 0 {
        return Err(Error::InvalidDimensions);
    }
    let mut axes = BTreeSet::new();
    for exchange in exchanges {
        if exchange.process_index >= process_count {
            return Err(Error::InvalidIndex);
        }
        if exchange.flow.id.is_empty() || exchange.flow.version.is_empty() {
            return Err(Error::InvalidIdentity);
        }
        if !exchange.normalized_amount.is_finite() {
            return Err(Error::NonFinite);
        }
        axes.insert(exchange.flow.clone());
    }
    let flows: Vec<_> = axes.into_iter().collect();
    let positions: BTreeMap<_, _> = flows
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, k)| (k, i))
        .collect();
    let mut b = BTreeMap::new();
    for exchange in exchanges {
        checked_add(
            &mut b,
            (positions[&exchange.flow], exchange.process_index),
            exchange.normalized_amount,
        )?;
    }
    let mut seen = BTreeSet::new();
    let mut c = BTreeMap::new();
    let mut unmatched = 0;
    for method in methods {
        if method.index >= impact_count || !seen.insert(method.index) {
            return Err(Error::MethodInventory);
        }
        let mut groups: BTreeMap<usize, Vec<&Factor>> = BTreeMap::new();
        for factor in &method.factors {
            if let Some(&flow) = positions.get(&factor.flow) {
                if !factor.value.is_finite() {
                    return Err(Error::NonFinite);
                }
                groups.entry(flow).or_default().push(factor);
            }
        }
        for flow in 0..flows.len() {
            let Some(group) = groups.get(&flow) else {
                unmatched += 1;
                continue;
            };
            let defaults: Vec<_> = group.iter().filter(|f| is_default(&f.location)).collect();
            // This bounded historical repair must not choose among missing/duplicate source defaults.
            if defaults.len() != 1 {
                return Err(Error::AmbiguousDefault);
            }
            checked_add(&mut c, (method.index, flow), defaults[0].value)?;
        }
    }
    if seen.len() != impact_count {
        return Err(Error::MethodInventory);
    }
    Ok(Projection {
        flows,
        biosphere: triplets(b),
        characterization: triplets(c),
        unmatched_axis_methods: unmatched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(direction: Direction, version: &str) -> FlowKey {
        FlowKey {
            id: "flow".into(),
            version: version.into(),
            direction,
        }
    }
    fn exchange(direction: Direction, value: f64) -> Exchange {
        Exchange {
            flow: key(direction, "01.00.000"),
            process_index: 0,
            normalized_amount: value,
        }
    }
    fn factor(direction: Direction, value: f64, location: Location) -> Factor {
        Factor {
            flow: key(direction, "01.00.000"),
            value,
            location,
        }
    }
    #[test]
    fn directions_have_distinct_rows_and_regional_alternatives_are_not_added() {
        let result = project(
            1,
            1,
            &[
                exchange(Direction::Output, 2.0),
                exchange(Direction::Input, 3.0),
            ],
            &[Method {
                index: 0,
                factors: vec![
                    factor(Direction::Input, 4.0, Location::Absent),
                    factor(Direction::Output, 5.0, Location::Text("GLO".into())),
                    factor(Direction::Output, 100.0, Location::Text("DE".into())),
                ],
            }],
        )
        .unwrap();
        assert_eq!(
            result.flows.iter().map(|f| f.direction).collect::<Vec<_>>(),
            [Direction::Input, Direction::Output]
        );
        assert_eq!(
            result.biosphere,
            [
                Triplet {
                    row: 0,
                    col: 0,
                    value: 3.0
                },
                Triplet {
                    row: 1,
                    col: 0,
                    value: 2.0
                }
            ]
        );
        assert_eq!(
            result.characterization,
            [
                Triplet {
                    row: 0,
                    col: 0,
                    value: 4.0
                },
                Triplet {
                    row: 0,
                    col: 1,
                    value: 5.0
                }
            ]
        );
    }
    #[test]
    fn matching_other_version_or_direction_remains_uncharacterized() {
        let mut wrong = factor(Direction::Output, 1.0, Location::Absent);
        wrong.flow.version = "02.00.000".into();
        let result = project(
            1,
            1,
            &[exchange(Direction::Input, 1.0)],
            &[Method {
                index: 0,
                factors: vec![wrong, factor(Direction::Output, 9.0, Location::Absent)],
            }],
        )
        .unwrap();
        assert_eq!(result.unmatched_axis_methods, 1);
        assert_eq!(result.characterization, Vec::<Triplet>::new());
    }
    #[test]
    fn equal_duplicate_defaults_are_still_ambiguous() {
        let factors = vec![
            factor(Direction::Input, 1.0, Location::Absent),
            factor(Direction::Input, 1.0, Location::Text("GLO".into())),
        ];
        assert_eq!(
            project(
                1,
                1,
                &[exchange(Direction::Input, 2.0)],
                &[Method { index: 0, factors }]
            ),
            Err(Error::AmbiguousDefault)
        );
    }
    #[test]
    fn no_default_is_not_silently_replaced_by_a_regional_or_invalid_location() {
        for location in [
            Location::Text("DE".into()),
            Location::Text("glo".into()),
            Location::Other,
        ] {
            assert_eq!(
                project(
                    1,
                    1,
                    &[exchange(Direction::Input, 1.0)],
                    &[Method {
                        index: 0,
                        factors: vec![factor(Direction::Input, 4.0, location)]
                    }]
                ),
                Err(Error::AmbiguousDefault)
            );
        }
    }
    #[test]
    fn signed_subnormal_and_zero_structure_survive_without_epsilon_pruning() {
        let result = project(
            1,
            1,
            &[
                exchange(Direction::Input, -f64::from_bits(1)),
                exchange(Direction::Output, 0.0),
            ],
            &[Method {
                index: 0,
                factors: vec![
                    factor(Direction::Input, 1e-24, Location::Absent),
                    factor(Direction::Output, 0.0, Location::Absent),
                ],
            }],
        )
        .unwrap();
        assert_eq!(result.flows.len(), 2);
        assert_eq!(
            result.biosphere[0].value.to_bits(),
            (-f64::from_bits(1)).to_bits()
        );
        assert_eq!(
            result.characterization[0].value.to_bits(),
            1e-24_f64.to_bits()
        );
    }
    #[test]
    fn cancellation_removes_only_exact_zero_without_removing_the_axis() {
        let result = project(
            1,
            1,
            &[
                exchange(Direction::Input, 2.0),
                exchange(Direction::Input, -2.0),
            ],
            &[Method {
                index: 0,
                factors: vec![],
            }],
        )
        .unwrap();
        assert_eq!(result.flows.len(), 1);
        assert_eq!(result.biosphere, Vec::<Triplet>::new());
    }
    #[test]
    fn method_positions_must_be_complete_and_unique() {
        let x = [exchange(Direction::Input, 1.0)];
        assert_eq!(
            project(
                1,
                2,
                &x,
                &[Method {
                    index: 0,
                    factors: vec![]
                }]
            ),
            Err(Error::MethodInventory)
        );
        assert_eq!(
            project(
                1,
                2,
                &x,
                &[
                    Method {
                        index: 0,
                        factors: vec![]
                    },
                    Method {
                        index: 0,
                        factors: vec![]
                    }
                ]
            ),
            Err(Error::MethodInventory)
        );
    }
    #[test]
    fn bad_dimensions_indices_identity_and_nonfinite_arithmetic_fail() {
        assert_eq!(project(0, 1, &[], &[]), Err(Error::InvalidDimensions));
        let mut x = exchange(Direction::Input, 1.0);
        x.process_index = 1;
        assert_eq!(project(1, 1, &[x], &[]), Err(Error::InvalidIndex));
        let mut x = exchange(Direction::Input, 1.0);
        x.flow.version.clear();
        assert_eq!(project(1, 1, &[x], &[]), Err(Error::InvalidIdentity));
        assert_eq!(
            project(1, 1, &[exchange(Direction::Input, f64::NAN)], &[]),
            Err(Error::NonFinite)
        );
        assert_eq!(
            project(
                1,
                1,
                &[
                    exchange(Direction::Input, f64::MAX),
                    exchange(Direction::Input, f64::MAX)
                ],
                &[]
            ),
            Err(Error::NonFinite)
        );
    }
}
