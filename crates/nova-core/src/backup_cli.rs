use std::{fs, io::{self, IsTerminal, Read, Write}, os::unix::{ffi::OsStrExt, fs::{DirBuilderExt, OpenOptionsExt}}, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};
use rustix::termios::{self, LocalModes, OptionalActions, Termios};
use clap::Subcommand;
use crate::services::backup::{archive::Kind, extract, manager::{Manager, RunError}};

#[derive(Subcommand)]
pub enum BackupCommand {
    /// Configurar la contraseña de las copias
    Passphrase { #[arg(long, value_name="DIR")] state_dir: PathBuf },
    /// Crear una copia manual
    Now { #[arg(long, value_name="DIR")] state_dir: PathBuf },
    /// Mostrar las copias disponibles
    List { #[arg(long, value_name="DIR")] state_dir: PathBuf },
    /// Verificar una copia
    Verify { #[arg(help="Nombre de la copia en --state-dir, o ruta; use ./NOMBRE para un archivo local")] file: PathBuf, #[arg(long, value_name="DIR")] state_dir: Option<PathBuf> },
    /// Restaurar en un directorio nuevo
    Restore { #[arg(help="Nombre de la copia en --state-dir, o ruta; use ./NOMBRE para un archivo local")] file: PathBuf, #[arg(long, value_name="DIR")] state_dir: Option<PathBuf>, #[arg(long, value_name="DIR")] to: PathBuf },
}
struct WorkDir(PathBuf);
impl Drop for WorkDir { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }
fn work_dir(parent: &Path) -> Result<WorkDir,String> {
    extract::clean_stale(parent, std::ffi::OsStr::new(".verify-"));
    loop {
        let mut random=[0u8;16]; getrandom::fill(&mut random).map_err(|_| "No se pudo verificar la copia.".to_string())?;
        let name=format!(".verify-{}",random.iter().map(|b|format!("{b:02x}")).collect::<String>());
        let path=parent.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(())=>return Ok(WorkDir(path)), Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>continue,
            Err(_)=>return Err("No se pudo verificar la copia.".into()),
        }
    }
}
fn archive_file(file: &Path, state_dir: Option<&Path>) -> Result<(fs::File, bool, PathBuf), String> {
    let as_path=file.as_os_str().as_bytes().contains(&b'/') || state_dir.is_none();
    let missing=|| format!("La copia no está en esta instalación; para un archivo del directorio actual use ./{}.",file.display());
    let path=if as_path { file.to_path_buf() } else {
        let name=file.to_str().ok_or_else(missing)?;
        Manager::new(state_dir.unwrap()).path_of(name).ok_or_else(missing)?
    };
    let path=if path.is_absolute() { path } else { std::env::current_dir().map_err(|_| "Copia no encontrada.")?.join(path) };
    let input=fs::OpenOptions::new().read(true).custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path).map_err(|_| if as_path { "Copia no encontrada.".to_string() } else { missing() })?;
    if !input.metadata().map_err(|_| "Copia no encontrada.")?.is_file() { return Err("Copia no encontrada.".into()); }
    Ok((input,as_path,path))
}
fn report(info: &extract::Restored) {
    let date=chrono::DateTime::from_timestamp(info.created_at,0).map(|d| d.to_rfc3339()).unwrap_or_else(|| "desconocida".into());
    println!("Fecha: {date}\nVersión de core: {}\nArchivos: {}",info.core_version,info.files);
    for warning in &info.warnings { println!("Aviso: {}",crate::services::backup::warning_text(warning)); }
}

struct TerminalGuard(Option<Termios>);
impl TerminalGuard {
    fn restore(&mut self) -> Result<(), String> {
        if let Some(original)=self.0.take() {
            termios::tcsetattr(io::stdin(),OptionalActions::Now,&original).map_err(|_| "No se pudo restaurar el terminal.".to_string())?;
        }
        Ok(())
    }
}
impl Drop for TerminalGuard { fn drop(&mut self) { if let Err(error)=self.restore() { eprintln!("{error}"); } } }
fn read_secret(prompt: &str) -> Result<String, String> {
    let stdin=io::stdin();
    let mut guard=if stdin.is_terminal() {
        let original=termios::tcgetattr(&stdin).map_err(|_| "No se pudo leer la contraseña.".to_string())?;
        let mut changed=original.clone(); changed.local_modes.remove(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG);
        termios::tcsetattr(&stdin,OptionalActions::Now,&changed).map_err(|_| "No se pudo leer la contraseña.".to_string())?;
        Some(TerminalGuard(Some(original)))
    } else { None };
    print!("{prompt}"); io::stdout().flush().map_err(|_| "No se pudo leer la contraseña.".to_string())?;
    let mut value=String::new();
    if guard.is_some() {
        let mut bytes=Vec::new();
        loop {
            let mut byte=[0u8;1];
            if stdin.lock().read(&mut byte).map_err(|_| "No se pudo leer la contraseña.".to_string())? == 0 { return Err("No se pudo leer la contraseña.".into()); }
            match byte[0] {
                3 | 4 => return Err("Operación cancelada.".into()),
                b'\n' | b'\r' => break,
                127 | 8 => { while let Some(last)=bytes.pop() { if last & 0xc0 != 0x80 { break; } } },
                21 => bytes.clear(),
                0..=31 => (),
                b => bytes.push(b),
            }
        }
        value=String::from_utf8(bytes).map_err(|_| "No se pudo leer la contraseña.".to_string())?;
        println!();
    } else if stdin.read_line(&mut value).map_err(|_| "No se pudo leer la contraseña.".to_string())? == 0 { return Err("No se pudo leer la contraseña.".into()); }
    if let Some(guard)=guard.as_mut() { guard.restore()?; }
    drop(guard);
    while value.ends_with(['\n','\r']) { value.pop(); }
    Ok(value)
}
pub fn run(command: BackupCommand) -> Result<(), String> {
    match command {
        BackupCommand::Passphrase { state_dir } => {
            if !state_dir.join("core.db").is_file() { return Err("Ese directorio no es una instalación de Nova.".into()); }
            let manager=Manager::new(state_dir);
            println!("Si pierde la contraseña, las copias serán irrecuperables.");
            let current=if manager.configured() { Some(read_secret("Contraseña actual: ")?) } else { None };
            let new=read_secret("Contraseña nueva: ")?;
            let confirmation=read_secret("Repita la contraseña: ")?;
            if new!=confirmation { return Err("Las contraseñas no coinciden.".into()); }
            manager.set_passphrase(current.as_deref(),&new,true)?;
            println!("Contraseña configurada.");
        }
        BackupCommand::Now { state_dir } => {
            if !state_dir.join("core.db").is_file() { return Err("Ese directorio no es una instalación de Nova.".into()); }
            let now=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "No se pudo leer la fecha.".to_string())?.as_secs() as i64;
            let done=Manager::new(state_dir).run(Kind::Manual,now).map_err(|e|match e { RunError::NotConfigured=>"Configure primero la contraseña.".into(), RunError::Busy=>"Ya hay una copia en curso.".into(), RunError::Failed(s)=>s })?;
            println!("Archivo: {}\nTamaño: {} bytes",done.file,done.bytes);
            for warning in done.warnings { println!("Aviso: {}", crate::services::backup::warning_text(&warning)); }
        }
        BackupCommand::List { state_dir } => {
            for item in Manager::new(state_dir).list().map_err(|_| "No se pudieron listar las copias.".to_string())? {
                let date=chrono::DateTime::from_timestamp(item.created_at,0).ok_or("Fecha de copia inválida.")?;
                println!("{} {} {} {}",date.format("%Y-%m-%dT%H:%M:%SZ"),match item.kind { Kind::Manual=>"manual",Kind::Automatic=>"automática" },item.bytes,item.file);
            }
        }
        BackupCommand::Verify { file, state_dir } => {
            let (archive,as_path,path)=archive_file(&file,state_dir.as_deref())?;
            let pass=read_secret("Contraseña: ")?;
            let parent=if as_path { std::env::temp_dir() } else { state_dir.as_ref().unwrap().join("backups") };
            let work=work_dir(&parent)?;
            let info=extract::extract_file(&pass,archive,&work.0.join("state"),i64::from(crate::storage::SCHEMA_VERSION)).map_err(|e|e.to_string())?;
            println!("Archivo: {}",path.display());
            report(&info);
        }
        BackupCommand::Restore { file, state_dir, to } => {
            let (archive,_,path)=archive_file(&file,state_dir.as_deref())?;
            let pass=read_secret("Contraseña: ")?;
            let info=extract::extract_file(&pass,archive,&to,i64::from(crate::storage::SCHEMA_VERSION)).map_err(|e|e.to_string())?;
            println!("Archivo: {}",path.display());
            report(&info);
            println!("Restaurado en {}.",to.display());
            println!("Excluido: {}.",info.excluded.join(", "));
            println!("Detenga nova-core, aparte el estado anterior y coloque este directorio en su lugar; ejecute `nova-core brain --state-dir … setup` y arranque nova-core.");
            println!("Una copia antigua recupera certificados antiguos; los dispositivos emparejados después deben emparejarse de nuevo.");
        }
    }
    Ok(())
}
