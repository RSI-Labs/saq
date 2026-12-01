//! Minimal operable dashboard and Prometheus metrics.

use crate::Manager;

pub fn render() -> String {
    r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Saq Global Build Manager</title>
<style>
body{font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;max-width:1100px;margin:2rem auto;padding:0 1rem;background:#0e1116;color:#d7dde8}
h1{font-weight:600;letter-spacing:-.02em}
.card{background:#161b22;border:1px solid #2b313a;border-radius:10px;padding:1rem;margin:1rem 0}
pre{white-space:pre-wrap;word-break:break-word;font-size:.8rem;color:#9fb0c8}
button{background:#2563eb;color:white;border:0;border-radius:6px;padding:.5rem .8rem;margin:.2rem;cursor:pointer}
button.secondary{background:#374151}
table{width:100%;border-collapse:collapse}td,th{padding:.35rem;border-bottom:1px solid #2b313a;text-align:left;font-size:.85rem}
.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:1rem}
.metric{font-size:1.6rem;font-weight:600}
</style>
</head>
<body>
<h1>Saq Global Build Manager</h1>
<p>One reference-aware cache for every agent. <span id="status">loading…</span></p>
<div class="grid" id="cards"></div>
<div class="card">
  <h2>Operations</h2>
  <button onclick="post('/v1/gc',{})">Run GC</button>
  <button onclick="post('/v1/gc',{dry_run:true})" class="secondary">Dry-run GC</button>
  <button onclick="refresh()" class="secondary">Refresh</button>
</div>
<div class="card"><h2>Clients</h2><pre id="clients"></pre></div>
<div class="card"><h2>Artifacts</h2><pre id="artifacts"></pre></div>
<div class="card"><h2>Trash</h2><pre id="trash"></pre></div>
<div class="card"><h2>Actions</h2><pre id="actions"></pre></div>
<div class="card"><h2>Recent logs</h2><pre id="logs"></pre></div>
<script>
async function get(path){const r=await fetch(path);return await r.json()}
async function post(path,body){await fetch(path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});refresh()}
async function refresh(){
  try{
    const s=await get('/v1/status');
    document.getElementById('status').textContent='uptime '+s.uptime_seconds+'s';
    const cards=[['clients',s.clients],['artifacts',s.artifacts],['cache bytes',s.cache_bytes],['trash',s.trash],['actions',s.actions],['workers',s.workers]];
    document.getElementById('cards').innerHTML=cards.map(([k,v])=>`<div class="card"><div class="metric">${v}</div><div>${k}</div></div>`).join('');
    for(const [id,path] of [['clients','/v1/clients'],['artifacts','/v1/artifacts'],['trash','/v1/trash'],['actions','/v1/actions']]){
      document.getElementById(id).textContent=JSON.stringify(await get(path),null,2);
    }
    document.getElementById('logs').textContent=JSON.stringify((await get('/v1/logs?limit=30')).logs,null,2);
  }catch(e){document.getElementById('status').textContent='error: '+e}
}
refresh();setInterval(refresh,5000);
</script>
</body>
</html>"#.to_string()
}

pub fn metrics(manager: &Manager) -> String {
    let state = &manager.state;
    let mut out = String::new();
    out.push_str("# HELP saq_clients Registered clients\n# TYPE saq_clients gauge\n");
    out.push_str(&format!("saq_clients {}\n", state.clients.len()));
    out.push_str("# HELP saq_artifacts Cached artifacts\n# TYPE saq_artifacts gauge\n");
    out.push_str(&format!("saq_artifacts {}\n", state.artifacts.len()));
    out.push_str("# HELP saq_cache_bytes Cache bytes\n# TYPE saq_cache_bytes gauge\n");
    out.push_str(&format!("saq_cache_bytes {}\n", state.cache_bytes()));
    out.push_str("# HELP saq_artifact_hits Cache hits\n# TYPE saq_artifact_hits counter\n");
    out.push_str(&format!(
        "saq_artifact_hits {}\n",
        state.metrics.artifact_hits
    ));
    out.push_str("# HELP saq_artifact_misses Cache misses\n# TYPE saq_artifact_misses counter\n");
    out.push_str(&format!(
        "saq_artifact_misses {}\n",
        state.metrics.artifact_misses
    ));
    out.push_str("# HELP saq_compiles_claimed Compile actions claimed\n# TYPE saq_compiles_claimed counter\n");
    out.push_str(&format!(
        "saq_compiles_claimed {}\n",
        state.metrics.compiles_claimed
    ));
    out.push_str("# HELP saq_gc_runs GC runs\n# TYPE saq_gc_runs counter\n");
    out.push_str(&format!("saq_gc_runs {}\n", state.metrics.gc_runs));
    out.push_str("# HELP saq_evicted_bytes Evicted bytes\n# TYPE saq_evicted_bytes counter\n");
    out.push_str(&format!(
        "saq_evicted_bytes {}\n",
        state.metrics.evicted_bytes
    ));
    out
}
