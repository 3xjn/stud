mod load;
mod metrics;
use crate::{mcp_client::Client, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fmt::Write, fs, path::Path, time::Duration};

pub struct Options<'a> {
    pub seconds: u32,
    pub target_fps: u32,
    pub top: u32,
    pub save: Option<&'a Path>,
    pub compare: Option<&'a Path>,
}
#[derive(Deserialize)]
struct Tree {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    functions: Vec<Function>,
    elapsed: f64,
}
#[derive(Deserialize)]
struct Node(f64, f64, Vec<(usize, usize)>);
#[derive(Serialize, Deserialize, Default)]
struct Function {
    #[serde(default, alias = "Name")]
    name: String,
    #[serde(default, alias = "Source")]
    source: String,
    #[serde(default, alias = "Line")]
    line: i64,
    #[serde(default)]
    self_ms: f64,
    #[serde(default)]
    total_ms: f64,
}

impl Tree {
    fn ranked(mut self, top: u32) -> Result<Vec<Function>> {
        // Studio indexes both arrays from one. Track which functions are on
        // the current stack, so sibling calls count but recursive totals don't.
        let mut active = vec![0usize; self.functions.len() + 1];
        let mut stack: Vec<_> = self.roots.iter().map(|&root| (0, Some(root))).collect();
        let mut visited = vec![false; self.nodes.len() + 1];
        while let Some((id, node)) = stack.pop() {
            let Some(node) = node else {
                active[id] -= 1;
                continue;
            };
            if node == 0 {
                return Err("invalid zero profile node".into());
            }
            let Node(duration, total, edges) =
                self.nodes.get(node - 1).ok_or("invalid profile node")?;
            if visited[node] {
                return Err("invalid profiler call tree".into());
            }
            visited[node] = true;
            if id != 0 {
                let f = self
                    .functions
                    .get_mut(id - 1)
                    .ok_or("invalid profile function")?;
                f.self_ms += duration * 1000.;
                if active[id] == 0 {
                    f.total_ms += total * 1000.;
                }
                active[id] += 1;
                stack.push((id, None));
            }
            stack.extend(edges.iter().map(|&(id, child)| (id, Some(child))));
        }
        self.functions.retain(|f| f.total_ms > 0. || f.self_ms > 0.);
        self.functions.sort_by(|a, b| {
            b.self_ms
                .total_cmp(&a.self_ms)
                .then(b.total_ms.total_cmp(&a.total_ms))
        });
        self.functions.truncate(top as usize);
        for f in &mut self.functions {
            if f.source.is_empty() {
                f.source = "<unknown>".into();
            }
            if f.name.is_empty() {
                f.name = format!("{}:{}", f.source, f.line);
            }
        }
        Ok(self.functions)
    }
}
#[derive(Deserialize)]
struct Baseline {
    target_fps: u32,
    frames: metrics::Frames,
    load: load::Load,
}

/// Studio cuts a tool result off at 100,000 characters, so park the JSON in
/// the VM and read it back in pieces. The `>` keeps a piece from parsing as JSON.
fn fetch(mut execute: impl FnMut(&str) -> Result<Value>, src: &str) -> Result<Value> {
    let parked = execute(&format!(
        "local json = (function()\n{src}\nend)()\n_G.__stud_profile = json\nreturn \">\" .. #json"
    ))?;
    let piece = |v: &Value| -> Result<String> {
        let s = v.as_str().and_then(|s| s.strip_prefix('>'));
        Ok(s.ok_or_else(|| format!("unexpected profile result: {v}"))?
            .to_owned())
    };
    let len: usize = piece(&parked)?.parse()?;
    let mut json = String::with_capacity(len);
    while json.len() < len {
        let next = piece(&execute(&format!(
            "local s, i = _G.__stud_profile, {}\nlocal j = math.min(i + 79999, #s)\n\
             while j < #s and bit32.band(string.byte(s, j + 1), 0xC0) == 0x80 do j -= 1 end\n\
             if j == #s then _G.__stud_profile = nil end\nreturn \">\" .. string.sub(s, i, j)",
            json.len() + 1
        ))?)?;
        if next.is_empty() {
            return Err("profile result ended early".into());
        }
        json.push_str(&next);
    }
    Ok(serde_json::from_str(&json)?)
}

pub fn run(client: &mut Client, id: &str, pid: u32, opt: Options) -> Result<(Value, String)> {
    let Options {
        seconds,
        target_fps,
        top,
        save,
        compare,
    } = opt;
    let old = compare
        .map(|path| -> Result<Baseline> {
            let old: Baseline = serde_json::from_slice(&fs::read(path)?)?;
            if old.target_fps != target_fps {
                return Err(format!("comparison requires --target-fps {}", old.target_fps).into());
            }
            Ok(old)
        })
        .transpose()?;
    client.timeout = Duration::from_secs(u64::from(seconds) + 15);
    let mut execute = |src: &str| -> Result<Value> {
        fetch(
            |code| client.execute(id, "Client", code),
            &format!("local seconds = {seconds}\n{src}"),
        )
    };
    let sample = std::thread::spawn(move || load::sample(pid, seconds));
    let dt: Vec<f64> = serde_json::from_value(execute(include_str!("profile/frames.luau"))?)?;
    let frames = metrics::frames(&dt, target_fps)?;
    let load = sample.join().map_err(|_| "CPU sampling failed")??;
    let tree: Tree = serde_json::from_value(execute(include_str!("profile/functions.luau"))?)?;
    let elapsed = tree.elapsed;
    let functions = tree.ranked(top)?;
    let comparison = old.map(|old| metrics::compare(&old.frames, &frames, &old.load, &load));
    let mut text = format!(
        "Client | separate passes: {seconds}s frames, {elapsed:.2}s Luau (1 kHz) | target {target_fps} FPS\n"
    );
    writeln!(
        text,
        "         FPS   median      p95      p99      max (ms)    over budget"
    )?;
    let buckets = frames
        .buckets
        .iter()
        .map(|s| (format!("{}s", s.start_second), s));
    for (label, s) in std::iter::once(("all".to_owned(), &frames.overall)).chain(buckets) {
        writeln!(
            text,
            "{label:>5} {:6.1} {:8.2} {:8.2} {:8.2} {:8.2}       {}/{} ({:.1}%)",
            s.fps, s.median_ms, s.p95_ms, s.p99_ms, s.max_ms, s.over, s.count, s.over_percent
        )?;
    }
    write!(text, "CPU {:.1}% | busiest", load.cpu_percent)?;
    if pid == 0 {
        text.push_str(" (Studio PID unknown, may include target)");
    }
    for p in &load.others {
        write!(text, "  {} {:.1}%", p.name, p.cpu_percent)?;
    }
    writeln!(text, "\n self ms  total ms  function  source:line")?;
    for f in &functions {
        let location = format!("{}:{}", f.source, f.line);
        write!(text, "{:8.2} {:9.2}  {}", f.self_ms, f.total_ms, f.name)?;
        if f.name != location {
            write!(text, "  {location}")?;
        }
        text.push('\n');
    }
    if let Some(c) = &comparison {
        let delta = |k: &str| c[k].as_f64().unwrap_or_default();
        writeln!(text,
            "Change: FPS {:+.1}, median {:+.2} ms, p95 {:+.2} ms, p99 {:+.2} ms, max {:+.2} ms, over {:+.1} pp, CPU {:+.1} pp",
            delta("fps"), delta("median_ms"), delta("p95_ms"), delta("p99_ms"),
            delta("max_ms"), delta("over_percentage_points"), delta("cpu_percentage_points")
        )?;
        if c["load_warning"] == true {
            writeln!(
                text,
                "WARNING: machine load changed substantially; compare with care."
            )?;
        }
    }
    let value = json!({
        "studio_id":id, "target_fps":target_fps, "seconds_per_pass":seconds,
        "separate_passes":true, "sample_hz":1000, "sample_seconds":elapsed,
        "frames":frames, "load":load, "target_pid_excluded":pid!=0,
        "functions":functions, "comparison":comparison
    });
    if let Some(path) = save {
        fs::write(path, serde_json::to_vec_pretty(&value)?)?;
    }
    Ok((value, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_results_arrive_in_pieces() {
        let expected = json!(["é".repeat(150_000)]);
        let text = expected.to_string();
        let mut calls = 0;
        let got = fetch(
            |_| {
                calls += 1;
                Ok(json!(match calls {
                    1 => format!(">{}", text.len()),
                    n => {
                        let cut = |i: usize| (i * 80_000).min(text.len()) & !1;
                        format!(">{}", &text[cut(n - 2)..cut(n - 1)])
                    }
                }))
            },
            "",
        );
        assert_eq!(got.unwrap(), expected);
        assert_eq!(calls, 5);
        assert!(fetch(|_| Ok(json!("boom")), "").is_err());
    }
    #[test]
    fn recursive_and_sibling_calls() {
        let tree = Tree {
            elapsed: 1.,
            roots: vec![1],
            functions: vec![Function::default(), Function::default()],
            nodes: vec![
                Node(0., 1., vec![(1, 2), (2, 4)]),
                Node(0.125, 0.75, vec![(1, 3)]),
                Node(0.625, 0.625, vec![]),
                Node(0.125, 0.25, vec![(1, 5)]),
                Node(0.125, 0.125, vec![]),
            ],
        };
        let f = tree.ranked(2).unwrap();
        assert_eq!((f[0].self_ms, f[0].total_ms), (875., 875.));
        assert_eq!((f[1].self_ms, f[1].total_ms), (125., 250.));
    }
}
