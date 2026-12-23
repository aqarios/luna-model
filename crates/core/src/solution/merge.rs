//! Merge helpers for combining solution tables.

use indexmap::IndexMap;
use lunamodel_error::{LunaModelError, LunaModelResult};

use super::Solution;
use crate::Model;

impl Solution {
    /// Merges multiple solutions that share the same variable schema and sense.
    ///
    /// The merge is performed by appending the column-oriented storage for each
    /// participating solution and then aggregating duplicate rows. Evaluated
    /// fields that not all solutions have leave the merged solution. If `model` is
    /// provided, the merged solution is re-evaluated afterwards so derived fields
    /// such as objective values and feasibility reflect the final merged state.
    /// `tol` is only used during that optional re-evaluation, where it controls
    /// floating-point constraint comparisons.
    pub fn merge_many(
        solutions: &[Solution],
        model: Option<&Model>,
        tol: Option<f64>,
    ) -> LunaModelResult<Solution> {
        if solutions.is_empty() {
            return Ok(Solution::default());
        }

        let mut merged = solutions[0].clone();

        for solution in &solutions[1..] {
            merged.append_rows(solution)?;
        }

        merged.aggregate()?;
        if let Some(m) = model {
            merged = m.evaluate_solution_with_tol(&merged, tol)?;
        }
        Ok(merged)
    }
    /// Appends the rows of `other` and combines duplicate rows.
    ///
    /// The result equals [`Solution::merge_many`] of `self` and `other` without
    /// a model. Fields that only one of the two solutions has (raw energies,
    /// objective values, feasibility, timing, and constraint and bound flags)
    /// leave the solution, since the other rows have no value for them.
    ///
    /// # Errors
    ///
    /// [`LunaModelError::UnsupportedOperation`] if the senses or the variable
    /// names differ, [`LunaModelError::Dtype`] if the type of a variable
    /// differs, and every error of [`Solution::aggregate`]. Then `self` does
    /// not change.
    pub fn append(&mut self, other: &Solution) -> LunaModelResult<()> {
        // Work on a copy, such that an error leaves `self` unchanged.
        let mut merged = self.clone();
        merged.append_rows(other)?;
        merged.aggregate()?;
        *self = merged;
        Ok(())
    }

    /// Appends the rows of `other` without combining duplicates. An error can
    /// leave `self` with a part of the rows.
    fn append_rows(&mut self, other: &Solution) -> LunaModelResult<()> {
        if self.sense != other.sense {
            return Err(LunaModelError::UnsupportedOperation(
                "solutions with different sense cannot be merged.".into(),
            ));
        }
        if self.samples.len() != other.samples.len()
            || !other.samples.keys().all(|v| self.samples.contains_key(v))
        {
            return Err(LunaModelError::UnsupportedOperation(
                "solutions with different variables cannot be merged.".into(),
            ));
        }

        for (var, col) in &other.samples {
            self.samples[var].append(col)?;
        }

        let rows = (self.counts.len(), other.counts.len());
        append_flags(&mut self.constraints, &other.constraints, rows);
        append_flags(&mut self.variable_bounds, &other.variable_bounds, rows);

        self.counts.extend_from_slice(&other.counts);
        append_optional(&mut self.raw_energies, &other.raw_energies);
        append_optional(&mut self.obj_values, &other.obj_values);
        append_optional(&mut self.feasible, &other.feasible);

        match &other.timing {
            None => self.timing = None,
            Some(t) => {
                if let Some(timing) = self.timing.as_mut() {
                    timing.merge(t)
                }
            }
        }
        Ok(())
    }
}

/// Appends `from` to `into`, or clears `into` if one of them has no values.
fn append_optional<T: Copy>(into: &mut Option<Vec<T>>, from: &Option<Vec<T>>) {
    match (into.as_mut(), from) {
        (Some(into), Some(from)) => into.extend_from_slice(from),
        _ => *into = None,
    }
}

/// Appends the flags of each name that both maps have, and drops all others.
///
/// `rows` holds the row counts of both solutions. A solution without rows lacks
/// no flags, so the flags of the other one stay.
fn append_flags(
    into: &mut IndexMap<String, Vec<bool>>,
    from: &IndexMap<String, Vec<bool>>,
    rows: (usize, usize),
) {
    match rows {
        (_, 0) => {}
        (0, _) => *into = from.clone(),
        _ => into.retain(|name, flags| {
            from.get(name)
                .map(|new| flags.extend_from_slice(new))
                .is_some()
        }),
    }
}
