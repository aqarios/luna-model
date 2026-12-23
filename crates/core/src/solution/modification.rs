//! Mutation operations for column-oriented solutions.

use indexmap::IndexMap;
use lunamodel_error::LunaModelResult;
use lunamodel_types::{Bias, Vtype};

use crate::solution::{Assignment, Column};

use super::Solution;

impl Solution {
    /// Appends a sample row to the solution.
    ///
    /// The incoming row is keyed by variable name to match the solution's
    /// index-independent representation. Existing columns are appended in place;
    /// missing columns are created on demand using the assignment type of the
    /// provided value.
    pub fn push(
        &mut self,
        sample: IndexMap<String, Assignment>,
        counts: usize,
        energy: Option<Bias>,
    ) -> LunaModelResult<()> {
        // First, let's check that the keys of the sample and the samples are equal.
        self.counts.push(counts);
        energy.and_then(|e| {
            self.raw_energies.as_mut().map(|r| {
                let _: () = r.push(e);
            })
        });
        for (key, a) in sample {
            if let Some(col) = self.samples.get_mut(&key) {
                col.push(a)?;
            } else {
                self.samples.insert(key, Column::with(a));
            }
        }

        Ok(())
    }

    /// Adds an empty binary column for a variable name.
    pub fn add_empty_binary(&mut self, var: String) {
        self.samples.insert(var, Column::empty_binary());
    }

    /// Adds an empty spin column for a variable name.
    pub fn add_empty_spin(&mut self, var: String) {
        self.samples.insert(var, Column::empty_spin());
    }

    /// Adds an empty integer column for a variable name.
    pub fn add_empty_integer(&mut self, var: String) {
        self.samples.insert(var, Column::empty_integer());
    }

    /// Adds an empty real column for a variable name.
    pub fn add_empty_real(&mut self, var: String) {
        self.samples.insert(var, Column::empty_real());
    }

    /// Replaces or inserts a binary column from raw numeric data.
    pub fn add_binary(
        &mut self,
        var: String,
        data: Vec<f64>,
        tol: Option<f64>,
    ) -> LunaModelResult<()> {
        let mut col = Column::empty_binary();
        data.iter().try_for_each(|e| col.try_push(*e, tol))?;
        self.samples.insert(var, col);
        Ok(())
    }

    /// Replaces or inserts a spin column from raw numeric data.
    pub fn add_spin(
        &mut self,
        var: String,
        data: Vec<f64>,
        tol: Option<f64>,
    ) -> LunaModelResult<()> {
        let mut col = Column::empty_spin();
        data.iter().try_for_each(|e| col.try_push(*e, tol))?;
        self.samples.insert(var, col);
        Ok(())
    }

    /// Replaces or inserts an integer column from raw numeric data.
    pub fn add_integer(
        &mut self,
        var: String,
        data: Vec<f64>,
        tol: Option<f64>,
    ) -> LunaModelResult<()> {
        let mut col = Column::empty_integer();
        data.iter().try_for_each(|e| col.try_push(*e, tol))?;
        self.samples.insert(var, col);
        Ok(())
    }

    /// Replaces or inserts a real-valued column.
    pub fn add_real(&mut self, var: String, data: Vec<f64>) {
        self.samples.insert(var, Column::real(data));
    }

    /// Dispatches to the appropriate typed column insertion helper.
    pub fn add_col(
        &mut self,
        vtype: Vtype,
        var: String,
        data: Vec<f64>,
        tol: Option<f64>,
    ) -> LunaModelResult<()> {
        match vtype {
            Vtype::Binary => self.add_binary(var, data, tol),
            Vtype::Spin => self.add_spin(var, data, tol),
            Vtype::Integer => self.add_integer(var, data, tol),
            Vtype::Real => {
                self.add_real(var, data);
                Ok(())
            }
            Vtype::InvertedBinary => Ok(()),
        }
    }

    /// Removes a single variable column by name.
    pub fn remove_col(&mut self, var: &str) -> Option<Column> {
        self.samples.shift_remove(var)
    }

    /// Removes many variable columns by name and returns the removed columns.
    pub fn remove_cols(&mut self, vars: &[String]) -> Vec<Option<Column>> {
        vars.iter()
            .map(|var| self.samples.shift_remove(var))
            .collect()
    }

    /// Lazily removes many variable columns by name.
    pub fn iter_remove_cols(&mut self, vars: &[String]) -> impl Iterator<Item = Option<Column>> {
        vars.iter().map(|var| self.samples.shift_remove(var))
    }

    /// Combines duplicate sample rows into one row and sums their counts.
    ///
    /// Two rows are duplicates if every value has the same `Display` string.
    /// For the `f64` values of a column, this is bit equality, with two
    /// exceptions: all NaNs are one value, and `-0.0` differs from `0.0`. The
    /// first row of each set of duplicates keeps its place and its evaluated
    /// fields (objective value, feasibility, constraint and bound flags), and
    /// gets the counts of its later copies, which leave the solution.
    ///
    /// With the `parallel` Cargo feature, inputs of at least 200,000 values
    /// (rows times columns) use up to 4 threads, but no more than
    /// `LM_THREADS` allows (all threads if it is unset or `0`). The result does
    /// not depend on the number of threads.
    ///
    /// # Errors
    ///
    /// [`LunaModelError::SampleIncorrectLength`] if the solution has duplicate
    /// rows and a column, a constraint or bound flag vector, the raw energies,
    /// the objective values or the feasibility do not have one entry per count.
    /// Then the solution does not change. Without duplicates, the solution
    /// does not change whatever the lengths are. [`LunaModelError::Computation`]
    /// if `LM_THREADS` holds no non-negative integer.
    ///
    /// [`LunaModelError::SampleIncorrectLength`]: lunamodel_error::LunaModelError::SampleIncorrectLength
    /// [`LunaModelError::Computation`]: lunamodel_error::LunaModelError::Computation
    pub fn aggregate(&mut self) -> LunaModelResult<()> {
        super::aggregate::aggregate(self)
    }
}
