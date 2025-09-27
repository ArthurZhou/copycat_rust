#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::Local;
use fern::Dispatch;
use log::{error, info, warn};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

#[derive(Debug, Deserialize, Clone)]
struct Config {
    destination: String,
    targets: Vec<String>,
    priority: Option<Vec<String>>, // 优先列表，严格匹配相对路径
}

impl Config {
    fn load(path: &str) -> io::Result<Self> {
        let mut f = fs::File::open(path)?;
        let mut buf = String::new();
        f.read_to_string(&mut buf)?;
        let cfg: Config = toml::from_str(&buf).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TOML parse error: {}", e),
            )
        })?;
        Ok(cfg)
    }
}

fn cp_all(
    src: &Path,
    dst: &Path,
    target_label: &str,
    priority: Option<&Vec<String>>,
    root: &Path,
) -> io::Result<()> {
    if !src.exists() {
        warn!("({}) Source path does not exist: {}", target_label, src.display());
        return Ok(()); // 跳过
    }

    if src.is_file() {
        let dst_file = if dst.is_dir() {
            dst.join(src.file_name().unwrap())
        } else {
            dst.to_path_buf()
        };

        if dst_file.exists() {
            if let Err(e) = fs::remove_file(&dst_file) {
                error!("({}) Failed to remove existing file {}: {}", target_label, dst_file.display(), e);
                return Ok(()); // 跳过
            }
        }

        let rel_path = src
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace("\\", "/");

        let is_priority = priority.as_ref().map_or(false, |plist| {
            plist.iter().any(|p| rel_path == *p || rel_path.starts_with(&format!("{}/", p)))
        });

        if let Err(e) = fs::copy(src, &dst_file) {
            error!("({}) Failed to copy file {} -> {}: {}", target_label, src.display(), dst_file.display(), e);
            return Ok(()); // 跳过
        }

        if is_priority {
            info!("({}) [PRIORITY] Copied file: {} -> {}", target_label, src.display(), dst_file.display());
        } else {
            info!("({}) Copied file: {} -> {}", target_label, src.display(), dst_file.display());
        }
        return Ok(());
    }

    if !dst.exists() {
        if let Err(e) = fs::create_dir_all(dst) {
            error!("({}) Failed to create directory {}: {}", target_label, dst.display(), e);
            return Ok(()); // 跳过
        }
    }

    let mut entries: Vec<_> = match fs::read_dir(src) {
        Ok(entries) => entries.filter_map(|e| e.ok()).collect(),
        Err(e) => {
            error!("({}) Failed to read directory {}: {}", target_label, src.display(), e);
            return Ok(());
        }
    };

    // 排序优先级
    entries.sort_by_key(|entry| {
        let sp = entry.path();
        let rel_path = sp
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace("\\", "/");
        if priority.as_ref().map_or(false, |plist| {
            plist.iter().any(|p| rel_path == *p || rel_path.starts_with(&format!("{}/", p)))
        }) {
            0
        } else {
            1
        }
    });

    for entry in entries {
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let _ = cp_all(&sp, &dp, target_label, priority, root);
    }

    Ok(())
}

fn move_dir(
    src: &Path,
    dst: &Path,
    target_label: &str,
    priority: Option<&Vec<String>>,
    root: &Path,
) -> io::Result<()> {
    if let Err(e) = cp_all(src, dst, target_label, priority, root) {
        error!("({}) Move copy phase failed: {}", target_label, e);
    }

    if let Err(e) = fs::remove_dir_all(src) {
        error!("({}) Failed to remove source directory after move: {}", target_label, e);
    }

    Ok(())
}

fn bind(target: &Path, destination: &Path, time_name: &str, priority: Option<&Vec<String>>) {
    let auth = "27c2c59b-7a97-448d-8f41-df97fdaf89a1";
    let auth2 = "9bab544d-50dc-45d2-80fa-06d1b26ab2da";
    let target_label = target.to_string_lossy();

    loop {
        if target.exists() {
            let flag_file = target.join(".copyCat");
            if !flag_file.exists() {
                warn!(
                    "({}) Starting copy from [{}] to [{}]",
                    target_label,
                    target.display(),
                    destination.join(time_name).display()
                );
                if let Err(e) = cp_all(
                    target,
                    &destination.join(time_name),
                    &target_label,
                    priority,
                    target,
                ) {
                    error!("({}) Copy failed: {}", target_label, e);
                }
                warn!("({}) Done copying", target_label);
                break;
            } else {
                match fs::read_to_string(&flag_file) {
                    Ok(content) if content == auth => info!("({}) Pass", target_label),
                    Ok(content) if content == auth2 => {
                        info!("({}) Move", target_label);
                        if let Err(e) = move_dir(
                            destination,
                            &target.join(format!("copyCat-{}", time_name)),
                            &target_label,
                            priority,
                            target,
                        ) {
                            error!("({}) Move failed: {}", target_label, e);
                        }
                    }
                    Ok(_) => {
                        warn!("({}) Unknown flag, fallback copy...", target_label);
                        if let Err(e) = cp_all(
                            target,
                            &destination.join(time_name),
                            &target_label,
                            priority,
                            target,
                        ) {
                            error!("({}) Copy failed: {}", target_label, e);
                        }
                    }
                    Err(e) => {
                        error!("({}) Failed to read .copyCat: {}", target_label, e);
                        return;
                    }
                }
                break;
            }
        } else {
            thread::sleep(Duration::from_secs(5));
        }
    }
}

fn start(target: String, destination: String, priority: Option<Vec<String>>) {
    let target_path = PathBuf::from(&target);
    let dest_path = PathBuf::from(&destination);
    let target_label = target.clone();

    info!(
        "({}) Monitoring target -> {}",
        target_label,
        dest_path.display()
    );
    info!("({}) Priority list: {:?}", target_label, priority);

    loop {
        let time_name = format!(
            "{}+{}",
            target.replace(":", "").replace("\\", ""),
            Local::now().format("%Y-%m-%dT%H-%M-%S")
        );
        bind(&target_path, &dest_path, &time_name, priority.as_ref());

        // 监控目标消失
        loop {
            if !target_path.exists() {
                warn!("({}) Target exited!", target_label);
                break;
            }
            thread::sleep(Duration::from_secs(5));
        }
    }
}

fn main() -> io::Result<()> {
    // 日志初始化
    Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "{} [{}] {}",
                Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                message
            ))
        })
        .level(log::LevelFilter::Info)
        .chain(std::io::stdout())
        .apply()
        .unwrap();

    info!("Starting copyCatR...");

    // 读取配置
    let cfg = Config::load("config.toml")?;
    if !Path::new(&cfg.destination).exists() {
        fs::create_dir_all(&cfg.destination)?;
    }

    for target in cfg.targets.clone() {
        let dest = cfg.destination.clone();
        let prio = cfg.priority.clone();
        thread::spawn(move || start(target, dest, prio));
    }

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}
