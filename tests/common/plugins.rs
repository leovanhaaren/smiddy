#![allow(dead_code)]
use crate::common::Home;
use serde_json::Value;
use std::fs;
#[path = "native.rs"]
pub mod native;
pub fn cli(h: &Home, args: &[&str]) -> Value {
    let output = h.cmd().args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
pub fn reload(h: &Home, config: &str) -> Value {
    fs::write(h.0.join(".config/plugins.toml"), config).unwrap();
    cli(h, &["plugins", "reload"])
}
pub fn external(h: &Home, name: &str, body: &str) -> String {
    fs::write(
        h.0.join(format!(".config/{name}.py")),
        format!(
            r#"
import sys,json,time,os
assert not any(k.endswith('_API_KEY') for k in os.environ)
assert 'SMIDDY_HOME' not in os.environ
for line in sys.stdin:
    req = json.loads(line)
    assert req['v']==1
    method,p=req['method'],req['params']
    result={{'on_event':True}} if method=='hello' else None
    {body}
    print(json.dumps(dict(v=1,id=req['id'],result=result)),flush=True)
"#
        ),
    )
    .unwrap();
    format!("[[plugin]]\nname='{name}'\ncommand=['/usr/bin/python3','-I','{name}.py']\n")
}
pub fn records(h: &Home, name: &str) -> Vec<Value> {
    h.events()
        .into_iter()
        .filter(|e| e["event"] == name)
        .collect()
}
pub fn file(h: &Home, name: &str) -> Vec<Value> {
    fs::read_to_string(h.0.join(".config").join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
