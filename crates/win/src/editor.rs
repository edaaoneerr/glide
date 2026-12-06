//! Visual layout editor: a tiny HTTP server on 127.0.0.1 only, started the
//! first time the user opens it from the tray.  Idle = a blocked accept().
//! Writes require a random per-run token, so other web pages cannot change
//! the layout.

use crate::shared::*;
use monkvm_core::{info, warn};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, OnceLock};

static STARTED: OnceLock<(u16, String)> = OnceLock::new();

#[derive(Serialize, Deserialize)]
struct MonState {
    name: String,
    id: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    source: Option<String>,
    win: Option<String>,
    mac: Option<String>,
}

#[derive(Serialize)]
struct State {
    monitors: Vec<MonState>,
    control: String,
    connected: bool,
    hotkeys: Vec<String>,
}

pub fn open(sh: &Arc<Shared>) {
    let (port, token) = STARTED
        .get_or_init(|| {
            let port = sh.cfg.read().unwrap().layout_editor.port;
            let token = monkvm_core::net::generate_key().replace(['+', '/', '='], "");
            let l = match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => l,
                Err(e) => {
                    warn!("editor: {e}");
                    return (0, String::new());
                }
            };
            let sh = sh.clone();
            let tk = token.clone();
            std::thread::Builder::new()
                .name("editor".into())
                .spawn(move || {
                    for s in l.incoming().flatten() {
                        let _ = serve(&sh, s, &tk);
                    }
                })
                .ok();
            info!("layout editor on 127.0.0.1:{port}");
            (port, token)
        })
        .clone();
    if port != 0 {
        crate::tray::open_path(&format!("http://127.0.0.1:{port}/?t={token}"));
    }
}

fn state(sh: &Shared) -> State {
    let w = sh.world.lock().unwrap();
    let monitors = w
        .monitors
        .iter()
        .enumerate()
        .map(|(i, m)| MonState {
            name: m.name.clone(),
            id: m.id.clone(),
            x: m.phys.x,
            y: m.phys.y,
            w: m.phys.w,
            h: m.phys.h,
            source: w.sources[i].map(|c| c.name().to_string()),
            win: w.display_of(monkvm_core::layout::Computer::Win, i).map(|d| format!("{} {:?}", d.name, d.rect)),
            mac: w.display_of(monkvm_core::layout::Computer::Mac, i).map(|d| format!("{} {:?}", d.name, d.rect)),
        })
        .collect();
    State {
        monitors,
        control: sh.control().name().into(),
        connected: w.mac_connected,
        hotkeys: sh.bindings.read().unwrap().iter().map(|b| b.action.label.clone()).collect(),
    }
}

fn serve(sh: &Arc<Shared>, s: TcpStream, token: &str) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0).min(1 << 20);
        }
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let authed = path.contains(&format!("t={token}"));
    let (code, ctype, out): (&str, &str, Vec<u8>) = match (method, path.split('?').next().unwrap_or("/")) {
        ("GET", "/") => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        ("GET", "/api/state") if authed => ("200 OK", "application/json", serde_json::to_vec(&state(sh)).unwrap()),
        ("POST", "/api/layout") if authed => match serde_json::from_slice::<Vec<MonState>>(&body) {
            Ok(v) => {
                save_layout(sh, v);
                ("200 OK", "application/json", b"{}".to_vec())
            }
            Err(e) => ("400 Bad Request", "text/plain", e.to_string().into_bytes()),
        },
        ("POST", "/api/hotkey") if authed => {
            let i: usize = String::from_utf8_lossy(&body).trim().parse().unwrap_or(usize::MAX);
            sh.event(Event::Hotkey(i));
            ("200 OK", "application/json", b"{}".to_vec())
        }
        ("POST", "/api/detect") if authed => {
            sh.event(Event::DetectSources);
            ("200 OK", "application/json", b"{}".to_vec())
        }
        _ => ("403 Forbidden", "text/plain", b"forbidden".to_vec()),
    };
    let mut s = s;
    write!(s, "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", out.len())?;
    s.write_all(&out)
}

fn save_layout(sh: &Arc<Shared>, v: Vec<MonState>) {
    {
        let mut cfg = sh.cfg.write().unwrap();
        for m in &v {
            if let Some(c) = cfg.monitors.iter_mut().find(|c| c.name == m.name) {
                c.x = m.x.round();
                c.y = m.y.round();
                c.w = m.w.round().max(10.0);
                c.h = m.h.round().max(10.0);
            }
        }
        if let Err(e) = cfg.save(&sh.cfg_path) {
            warn!("save layout: {e}");
        }
        let mut w = sh.world.lock().unwrap();
        for (i, m) in cfg.monitors().into_iter().enumerate() {
            if i < w.monitors.len() {
                w.monitors[i].phys = m.phys;
            }
        }
    }
    info!("layout saved from editor");
    sh.input(InputCmd::Refresh);
}

const PAGE: &str = r#"<!doctype html><html lang="tr"><head><meta charset="utf-8"><title>monkvm yerleşim</title>
<style>
body{font:14px system-ui,sans-serif;margin:0;background:#16181c;color:#e8e8e8}
header{padding:12px 16px;border-bottom:1px solid #333;display:flex;gap:16px;align-items:center}
#board{position:relative;height:60vh;margin:16px;background:#0f1013;border:1px solid #333;overflow:hidden}
.mon{position:absolute;border:2px solid #888;border-radius:4px;cursor:move;display:flex;flex-direction:column;
 justify-content:center;align-items:center;user-select:none;font-weight:600}
.mon small{font-weight:400;opacity:.8}
.Windows{background:#1d3f6e}.Mac{background:#6e461d}
.rs{position:absolute;right:0;bottom:0;width:12px;height:12px;background:#ccc;cursor:nwse-resize}
button{background:#2a2d33;color:#eee;border:1px solid #444;padding:6px 10px;border-radius:4px;cursor:pointer}
#keys button{margin:2px}
p{margin:0 16px;opacity:.75}
</style></head><body>
<header><b>Fiziksel monitör yerleşimi</b><span id="st"></span><button id="save">Kaydet</button><button id="det">Girişleri algıla</button></header>
<p>Monitörleri masandaki gibi sürükle; köşeden boyutlandır. Birim serbest (mm veya piksel), sadece oranlar ve komşuluk önemli.</p>
<div id="board"></div><div id="keys" style="margin:0 16px"></div><pre id="info" style="margin:16px;opacity:.7"></pre>
<script>
const T=new URLSearchParams(location.search).get('t');let S=null,scale=0.1,ox=40,oy=40;
async function load(){S=await (await fetch('/api/state?t='+T)).json();draw()}
function draw(){const b=document.getElementById('board');b.innerHTML='';
 let maxx=0,maxy=0;S.monitors.forEach(m=>{maxx=Math.max(maxx,m.x+m.w);maxy=Math.max(maxy,m.y+m.h)});
 scale=Math.min((b.clientWidth-80)/Math.max(maxx,1),(b.clientHeight-80)/Math.max(maxy,1));
 S.monitors.forEach((m,i)=>{const d=document.createElement('div');d.className='mon '+(m.source||'');
  Object.assign(d.style,{left:ox+m.x*scale+'px',top:oy+m.y*scale+'px',width:m.w*scale+'px',height:m.h*scale+'px'});
  d.innerHTML=m.name+'<small>'+m.id+'</small><small>'+(m.source||'?')+'</small>';
  const rs=document.createElement('div');rs.className='rs';d.appendChild(rs);
  drag(d,i,false);drag(rs,i,true);b.appendChild(d)});
 document.getElementById('st').textContent='Kontrol: '+S.control+(S.connected?' · Mac bağlı':' · Mac bağlı değil');
 document.getElementById('info').textContent=S.monitors.map(m=>m.name+'  Windows: '+(m.win||'-')+'  Mac: '+(m.mac||'-')).join('\n');
 const k=document.getElementById('keys');k.innerHTML='';S.hotkeys.forEach((h,i)=>{const x=document.createElement('button');x.textContent=h;
  x.onclick=()=>fetch('/api/hotkey?t='+T,{method:'POST',body:String(i)}).then(()=>setTimeout(load,300));k.appendChild(x)})}
function drag(el,i,resize){el.onpointerdown=e=>{e.stopPropagation();const m=S.monitors[i],sx=e.clientX,sy=e.clientY,o={...m};
 el.setPointerCapture(e.pointerId);el.onpointermove=ev=>{const dx=(ev.clientX-sx)/scale,dy=(ev.clientY-sy)/scale;
  if(resize){m.w=Math.max(50,o.w+dx);m.h=Math.max(50,o.h+dy)}else{m.x=o.x+dx;m.y=o.y+dy;snap(i)}
  const p=resize?el.parentElement:el;Object.assign(p.style,{left:ox+m.x*scale+'px',top:oy+m.y*scale+'px',width:m.w*scale+'px',height:m.h*scale+'px'})};
 el.onpointerup=()=>{el.onpointermove=null}}}
function snap(i){const m=S.monitors[i],t=30/scale;S.monitors.forEach((o,j)=>{if(i==j)return;
 [[o.x+o.w,'x'],[o.x-m.w,'x'],[o.x,'x'],[o.y,'y'],[o.y+o.h,'y'],[o.y-m.h,'y']].forEach(([v,a])=>{if(Math.abs(m[a]-v)<t)m[a]=v})})}
document.getElementById('save').onclick=async()=>{let mx=Math.min(...S.monitors.map(m=>m.x)),my=Math.min(...S.monitors.map(m=>m.y));
 S.monitors.forEach(m=>{m.x-=mx;m.y-=my});await fetch('/api/layout?t='+T,{method:'POST',body:JSON.stringify(S.monitors)});load()};
document.getElementById('det').onclick=()=>fetch('/api/detect?t='+T,{method:'POST'}).then(()=>setTimeout(load,1500));
load();
</script></body></html>"#;
