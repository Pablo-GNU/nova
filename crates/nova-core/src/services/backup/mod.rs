pub mod seal;

pub(crate) fn warning_text(code: &str) -> String {
    match code {
        "incomplete:brain/root/sessions" => "No se pudieron copiar las conversaciones",
        "incomplete:brain/root/work" => "No se pudo copiar la carpeta de trabajo",
        "incomplete:brain/root/.agents/skills" | "incomplete:brain/root/.gentle-shell/agent/skills" => "No se pudieron copiar las skills",
        "incomplete:brain/root/.gentle-shell/agent/agents" => "No se pudieron copiar los agentes",
        "memory_busy" => "La memoria estaba ocupada y no se incluyó",
        "memory_unreadable" => "No se pudo leer la memoria y no se incluyó",
        "rotation" => "No se pudieron borrar las copias antiguas",
        _ => "La copia está incompleta",
    }.into()
}

#[cfg(test)]
mod warning_tests {
    #[test] fn warning_text_table() {
        for (code, expected) in [
            ("incomplete:brain/root/sessions", "No se pudieron copiar las conversaciones"),
            ("incomplete:brain/root/work", "No se pudo copiar la carpeta de trabajo"),
            ("incomplete:brain/root/.agents/skills", "No se pudieron copiar las skills"),
            ("incomplete:brain/root/.gentle-shell/agent/skills", "No se pudieron copiar las skills"),
            ("incomplete:brain/root/.gentle-shell/agent/agents", "No se pudieron copiar los agentes"),
            ("memory_busy", "La memoria estaba ocupada y no se incluyó"),
            ("memory_unreadable", "No se pudo leer la memoria y no se incluyó"),
            ("rotation", "No se pudieron borrar las copias antiguas"),
            ("other", "La copia está incompleta"),
        ] { assert_eq!(super::warning_text(code), expected); }
    }
    #[cfg(unix)]
    #[test] fn emitted_codes_have_specific_text() {
        let codes = super::collect::AGENT_PATHS.iter().map(|p| super::collect::Warning::Incomplete(p).code())
            .chain([super::collect::Warning::MemoryBusy.code(), super::collect::Warning::MemoryUnreadable.code(), "rotation".into()]);
        for code in codes { assert_ne!(super::warning_text(&code), "La copia está incompleta", "{code}"); }
    }
}

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) mod manager;

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) mod extract;

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) mod archive;

#[cfg(unix)]
#[allow(dead_code)]
mod policy;

#[cfg(unix)]
#[allow(dead_code)]
mod collect;

#[cfg(unix)]
#[allow(dead_code)]
mod database;

#[cfg(unix)]
#[allow(dead_code)]
mod tree;

#[cfg(unix)]
#[allow(dead_code)]
mod pack;
