use super::Module;
use crate::ccname::{CCName, WasmName};
use anyhow::Result;
use std::collections::HashMap;
use wasmparser::{CustomSectionReader, IndirectNameMap, KnownCustom, Name, NameMap, Naming};

// stolen from wasmprinter
#[derive(Default)]
pub(super) struct NamingMap<'n> {
    names: HashMap<u32, WasmName<'n>>,
}

impl<'n> NamingMap<'n> {
    fn get(&self, index: u32) -> Option<WasmName<'n>> {
        self.names.get(&index).copied()
    }

    fn read(&mut self, map: NameMap<'n>) -> Result<()> {
        for naming in map {
            let Naming { index, name } = naming?;
            self.names.insert(index, name);
        }
        Ok(())
    }
}

// special naming map for locals keyed by (fn index, local index)
#[derive(Default)]
pub(super) struct LocalNamingMap<'n> {
    names: HashMap<u32, NamingMap<'n>>,
}

impl<'n> LocalNamingMap<'n> {
    fn get(&self, func: u32, local: u32) -> Option<WasmName<'n>> {
        self.names.get(&func)?.get(local)
    }

    fn read(&mut self, map: IndirectNameMap<'n>) -> Result<()> {
        for func in map {
            let func = func?;
            let mut func_names = NamingMap::default();
            func_names.read(func.names)?;
            self.names.insert(func.index, func_names);
        }
        Ok(())
    }
}

impl<'a> Module<'a> {
    pub(super) fn read_custom(&mut self, reader: CustomSectionReader<'a>) -> Result<()> {
        let KnownCustom::Name(reader) = reader.as_known() else {
            return Ok(());
        };
        for subsection in reader {
            match subsection? {
                Name::Function(map) => self.func_names.read(map)?,
                Name::Global(map) => self.global_names.read(map)?,
                Name::Memory(map) => self.memory_names.read(map)?,
                Name::Local(map) => self.local_names.read(map)?,
                Name::Table(map) => self.table_names.read(map)?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn func_name(&self, index: u32) -> CCName<'a> {
        CCName::Func(index, self.func_names.get(index))
    }

    pub(crate) fn global_name(&self, index: u32) -> CCName<'a> {
        CCName::Global(index, self.global_names.get(index))
    }

    pub(crate) fn memory_name(&self, index: u32) -> CCName<'a> {
        CCName::Memory(index, self.memory_names.get(index))
    }

    pub(crate) fn table_name(&self, index: u32) -> CCName<'a> {
        CCName::Table(index, self.table_names.get(index))
    }

    pub(crate) fn local_name(&self, func: u32, index: u32) -> CCName<'a> {
        CCName::Local(index, self.local_names.get(func, index))
    }
}
