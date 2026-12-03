//! Optional host diagnostics that do not participate in script execution.
use crate::value::{LocalHandle, SlotVal};
use crate::{LuaError, TableId, Value, Vm};
use std::sync::Arc;

/// Receives the first watched namespace crossed by a lookup and its missing string key.
/// This trusted callback must do bounded work. It cannot access the VM, return a script value,
/// or affect fuel. Wall/CPU profiling overhead is outside the script's resource accounting.
pub type MissingReadObserver = Arc<dyn Fn(TableId, &[u8]) + Send + Sync>;
/// Maximum number of tables that [`Vm::observe_missing_reads`] can watch at once.
pub const MAX_OBSERVED_TABLES: usize = 16;
pub(crate) struct TableReads {
    tables: Vec<LocalHandle>,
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
        self.check_active()?;
        if tables.len() > MAX_OBSERVED_TABLES {
            return Err(self.error("too many observed tables"));
        }
        for &table in tables {
            self.validate(Value::Table(table))?;
        }
        self.table_reads = observer.map(|observer| TableReads {
            tables: tables.iter().map(|t| t.0.to_local()).collect(),
            observer,
        });
        Ok(())
    }
    #[inline]
    pub(crate) fn missing_namespace(&self, table: LocalHandle) -> Option<LocalHandle> {
        self.table_reads
            .as_ref()
            .filter(|reads| reads.tables.contains(&table))
            .map(|_| table)
    }
    #[inline]
    pub(crate) fn report_missing(&self, table: Option<LocalHandle>, key: SlotVal) {
        if let (Some(table), Some(reads)) = (table, &self.table_reads) {
            if reads.tables.contains(&table) {
                if let SlotVal::String(s) = key {
                    (reads.observer)(self.to_table_id(table), self.heap.string(s));
                }
            }
        }
    }
}
