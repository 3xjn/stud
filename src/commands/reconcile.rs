use super::*;
use sync::{Options, Summary};

fn describe(cli: &Cli, report: &Summary, studio: &Value, hot: bool) -> String {
    let mut lines = Vec::new();
    let name = field(studio, "name");
    if matches!(cli.command, Command::Status { .. }) {
        lines.push(format!(
            "{name} [Edit]  {} local, {} Studio, {} conflicts, {} unchanged",
            report.push.len(),
            report.pull.len(),
            report.conflicts.len(),
            report.unchanged
        ));
    } else if matches!(cli.command, Command::Pull { .. }) {
        lines.push(format!(
            "{} {} script(s) from {name}",
            if report.dry_run {
                "would pull"
            } else {
                "pulled"
            },
            report.pull.len()
        ));
    } else {
        lines.push(format_sync_summary(report, name, hot, report.dry_run));
    }
    if let Some(branch) = &report.git.branch {
        let git = &report.git;
        let upstream = git.upstream.as_ref().map_or_else(
            || "no upstream".into(),
            |u| format!("{u} ({} ahead, {} behind)", git.ahead, git.behind),
        );
        lines.push(format!("Git {branch} • {upstream} • {} dirty", git.dirty));
    }
    if report.dry_run || matches!(cli.command, Command::Pull { .. }) {
        lines.extend(report.push.iter().map(|k| format!("↑ local   {k}")));
    }
    lines.extend(report.pull.iter().map(|k| format!("↓ Studio  {k}")));
    lines.extend(
        report
            .deleted_local
            .iter()
            .map(|k| format!("- removed locally  {k}")),
    );
    lines.extend(
        report
            .unmapped
            .iter()
            .map(|k| format!("? unmapped Studio script  {k}")),
    );
    lines.extend(report.conflicts.iter().map(|(k, v)| format!("! {k}  {v}")));
    for (key, versions) in &report.sources {
        for side in ["base", "local", "studio"] {
            if let Some(text) = versions[side].as_str() {
                lines.push(format!("--- {key} ({side})\n{text}"));
            }
        }
    }
    lines.join("\n")
}

fn watch_error(cli: &Cli, err: &str) {
    if cli.json {
        println!("{}", json!({"error":err}));
    } else {
        eprintln!("stud watch: {err}");
    }
}

// A transport restart must never silently pick another same-named window.
// Rebind a new ID only if the operator explicitly selects it after disconnect.
fn reconnect(
    cli: &Cli,
    old: &Value,
    previous_selection: &Option<String>,
) -> Result<(Client, Value)> {
    let mut c = Client::connect()?;
    let list = studios(&mut c)?;
    if let Some(s) = list.iter().find(|s| s["id"] == old["id"]) {
        return Ok((c, s.clone()));
    }
    if cli.studio.is_none() {
        let selection = working::read()?;
        if &selection != previous_selection {
            if let Some(id) = selection {
                if let Some(s) = list.iter().find(|s| s["id"] == id) {
                    return Ok((c, s.clone()));
                }
            }
        }
    }
    Err(format!("Studio {} disconnected. Waiting for this ID. After restart use stud use <id> or restart a pinned watch",field(old,"id")).into())
}

pub(super) fn run(
    cli: &Cli,
    mut client: Client,
    mut studio: Value,
    mut project: project::Project,
) -> Result<()> {
    let mut opt = Options::default();
    let mut watch = None;
    let mut fetch = false;
    match &cli.command {
        Command::Status { sources, .. } => {
            opt.dry_run = true;
            opt.sources = *sources;
        }
        Command::Pull {
            dry_run,
            accept_studio,
            ..
        } => {
            opt.pull_only = true;
            opt.dry_run = *dry_run;
            opt.accept_studio = accept_studio.clone();
        }
        Command::Watch {
            interval,
            no_fetch,
            dry_run,
            background,
            ..
        } => {
            if *background {
                return watcher::spawn(
                    cli,
                    &project.target,
                    field(&studio, "id"),
                    *interval,
                    *no_fetch,
                    *dry_run,
                );
            }
            watch = Some(*interval);
            fetch = !*no_fetch;
            opt.dry_run = *dry_run;
        }
        Command::Sync {
            hot,
            prune,
            force,
            dry_run,
            watch: continuous,
            interval,
            no_fetch,
            accept_local,
            accept_studio,
            ..
        } => {
            opt.hot = *hot;
            opt.prune = *prune;
            opt.force = *force;
            opt.dry_run = *dry_run;
            opt.accept_local = accept_local.clone();
            opt.accept_studio = accept_studio.clone();
            if *continuous {
                watch = Some(*interval);
                fetch = !*no_fetch;
            }
        }
        _ => unreachable!(),
    }
    if watch.is_none() {
        let report = sync::reconcile(&mut client, field(&studio, "id"), &project, &opt)?;
        print(
            cli,
            &serde_json::to_value(&report)?,
            &describe(cli, &report, &studio, opt.hot),
        );
        return Ok(());
    }
    let interval = watch.unwrap().max(Duration::from_millis(200));
    let watcher = watcher::Watcher::start(&project.target, field(&studio, "id"))?;
    let mut last = String::new();
    let mut selection = working::read()?;
    let mut next_fetch = Instant::now();
    let mut fetch_job: Option<thread::JoinHandle<Result<()>>> = None;
    let mut fetch_error = None;
    let mut disconnected = false;
    let mut first = true;
    let target = project.target.clone();
    #[cfg(windows)]
    let mut _active = None;
    if !cli.json {
        eprintln!(
            "Watching {} and Studio Edit (Ctrl-C to stop)",
            target.display()
        );
    }
    loop {
        if watcher.stop_requested(if first { Duration::ZERO } else { interval }) {
            return Ok(());
        }
        if fetch_job.as_ref().is_some_and(|j| j.is_finished()) {
            fetch_error = None;
            if let Err(e) = fetch_job
                .take()
                .unwrap()
                .join()
                .map_err(|_| "fetch thread stopped")?
            {
                watch_error(cli, &e.to_string());
                fetch_error = Some(e.to_string());
            }
        }
        if fetch && Instant::now() >= next_fetch && fetch_job.is_none() {
            let dir = project.directory.clone();
            fetch_job = Some(thread::spawn(move || sync::git::fetch(&dir)));
            next_fetch = Instant::now() + Duration::from_secs(300);
        }
        let result = (|| -> Result<Summary> {
            if disconnected {
                let (new_client, new_studio) = reconnect(cli, &studio, &selection)?;
                client = new_client;
                studio = new_studio;
                selection = working::read()?;
                #[cfg(windows)]
                {
                    _active = super::sessions::activity(field(&studio, "id"))?;
                }
                disconnected = false;
            }
            if !first {
                project = project::load(&target)?;
            }
            let result = sync::reconcile(&mut client, field(&studio, "id"), &project, &opt);
            opt.watch_tick = result.is_ok();
            if let Err(e) = &result {
                if !e.to_string().starts_with("sync blocked") {
                    disconnected = true;
                }
            }
            result
        })();
        first = false;
        match result {
            Ok(mut report) => {
                report.git.fetch_error = fetch_error.clone();
                let elapsed = report.elapsed_ms;
                report.elapsed_ms = 0;
                let key = serde_json::to_string(&report)?;
                report.elapsed_ms = elapsed;
                if key != last
                    || (!opt.dry_run && (!report.pull.is_empty() || !report.push.is_empty()))
                {
                    watcher.record(serde_json::to_value(&report)?, field(&studio, "id"))?;
                    print(
                        cli,
                        &serde_json::to_value(&report)?,
                        &describe(cli, &report, &studio, opt.hot),
                    );
                }
                last = key;
            }
            Err(e) => {
                let message = e.to_string();
                if last != message {
                    watcher.record(
                        json!({"error":message,"fetch_error":fetch_error}),
                        field(&studio, "id"),
                    )?;
                    watch_error(cli, &message);
                }
                last = message;
            }
        }
    }
}
