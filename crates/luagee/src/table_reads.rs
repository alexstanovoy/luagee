//! Optional host diagnostics that do not participate in script execution.
use crate::{LuaError, TableId, Value, Vm};
use std::rc::Rc;

/// Receives the first watched namespace crossed by a lookup and its missing string key.
/// This trusted callback must do bounded work. It cannot access the VM, return a script value,
/// or affect fuel. Wall/CPU profiling overhead is outside the script's resource accounting.
pub type MissingReadObserver = Rc<dyn Fn(TableId, &[u8])>;
pub const MAX_OBSERVED_TABLES: usize = 16;
pub(crate) struct TableReads {
    tables: Vec<TableId>,
    observer: MissingReadObserver,
}
impl Vm {
    /// Observe nil reads through ordinary indexing and the standard `rawget` function.
    /// A metatable that synthesizes a value does not produce a miss. A metatable error does.
    /// Host raw accesses are excluded. Watched tables are validated but are not kept alive.
    /// Installation changes neither script tables nor fuel; `None` removes the observer.
    pub fn observe_missing_reads(
        &mut self,
        tables: &[TableId],
        observer: Option<MissingReadObserver>,
    ) -> Result<(), LuaError> {
        self.validate(Value::Nil)?;
        if tables.len() > MAX_OBSERVED_TABLES {
            return Err(self.error("too many observed tables"));
        }
        for &table in tables {
            self.validate(Value::Table(table))?;
        }
        self.table_reads = observer.map(|observer| TableReads {
            tables: tables.to_vec(),
            observer,
        });
        Ok(())
    }
    pub(crate) fn missing_namespace(&self, table: TableId) -> Option<TableId> {
        self.table_reads
            .as_ref()
            .filter(|reads| reads.tables.contains(&table))
            .map(|_| table)
    }
    pub(crate) fn report_missing(&self, table: Option<TableId>, key: Value) {
        if let (Some(table), Some(reads)) = (table, &self.table_reads) {
            if reads.tables.contains(&table) {
                if let Some(name) = self.bytes(key) {
                    (reads.observer)(table, name);
                }
            }
        }
    }
}
