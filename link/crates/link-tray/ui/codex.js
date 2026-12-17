// Codex cannot grant itself access. This local control lives in the Link window.
let cx = { session: null, input: null, share: null, files: [], pending: '', note: '', busy: false }
let cxRefresh = false
const codexRequest = data => api('POST', '/v1/input/codex', data)
function paintSession() {
  const box = $('#codex-active'), s = cx.session
  box.hidden = !s?.active
  if (!s?.active) return
  const p = state.peers.find(p => p.id === s.peer)
  const t = Math.max(0, s.seconds)
  box.querySelector('span').textContent = 'Codex control · ' + (p?.name || 'Paired computer') + ' · ' +
    Math.floor(t/60) + ':' + String(t%60).padStart(2,'0') + ' remaining · ' + s.actions + (s.actions===1?' action':' actions')
}
async function codexPoll() {
  if (cxRefresh || cx.busy || !state.status) return
  cxRefresh = true
  try {
    const open = state.screen === 'codex'
    const session = await codexRequest({op:'status'})
    if(cx.busy) return
    cx.session = session
    paintSession()
    if(open){
      const [input,share,files] = await Promise.all([
        api('GET','/v1/input'), api('GET','/v1/screen/share'), api('GET','/v1/app/files?channel=evani.codex')
      ])
      if (!cx.busy) {
        Object.assign(cx,{input,share,files:files.files||[]})
        if (state.screen === 'codex') renderCodex()
      }
    }
  } catch(e) {
    cx.note = e.message
    cx.input = null
    if (state.screen === 'codex') renderCodex()
  } finally { cxRefresh = false }
}
async function codexChange(data){
  if (cx.busy) return
  cx.busy=true
  cx.pending=''
  try {
    cx.session=await codexRequest(data)
    cx.note=data.op==='stop'?'Control stopped. Screen sharing is managed separately in Screens.':''
  } catch(e){ cx.note=e.message }
  finally { cx.busy=false; paintSession(); renderCodex(); codexPoll() }
}
$('#codex-end').onclick=()=>codexChange({op:'stop'})
function renderCodex(){
  if (state.screen!=='codex') return
  const root=$('#screen-codex'), me=state.status?.device
  const active=cx.session?.active
  const ready=cx.share?.sharing&&cx.input?.enabled&&cx.input?.mode==='ready'&&!state.status?.paused
  const rows=state.peers.map(p=>{
    const inbound=cx.input?.peers?.find(x=>x.id===p.id)
    const can=ready&&inbound?.allowed&&p.link==='ready'
    const explaining=state.status?.paused?'Resume Link to allow control.':!inbound?.allowed?'Allow this computer in Keyboard & mouse.':!cx.share?.sharing?'Turn on Share this screen in Screens.':!cx.input?.enabled?'Turn on keyboard and mouse sharing.':cx.input?.mode!=='ready'?cx.input?.text:p.link_text
    const asked=cx.pending===p.id
    return `<article class="card"><div class="between"><div><h3>${esc(p.name)}</h3><span class="cd-id">${esc(p.os)} · ${esc(p.fingerprint)}</span></div>
      <span class="muted small">${esc(p.link_text)}</span></div>
      <p class="small">${esc(p.open?.text)}${p.resources?' · '+esc(p.resources.text):''}</p>
      ${active ? (p.id===cx.session.peer?'<p><b>Controlling this computer</b></p>':'') :
        can ? (asked ? `<p>Allow Codex on <b>${esc(p.name)}</b> to click, type and send files into this computer’s Link inbox for 15 minutes? Keep this computer attended.</p>
         <div class="row"><button class="btn primary" data-grant="${p.id}">Allow for 15 minutes</button><button class="btn" data-cancel-grant>Cancel</button></div>` :
         `<div class="row"><button class="btn" data-ask="${p.id}">Allow control from this computer…</button></div>`) :
        `<p class="muted small">${esc(explaining)}</p>`}
    </article>`
  }).join('')
  const files=cx.files.slice().sort((a,b)=>b.created_unix-a.created_unix).slice(0,8).map(f=>
    `<div class="card cd-file"><b>${esc(f.peer.name)}</b> · ${esc(f.direction)} · ${esc(f.state_text)}
    <div class="cd-id">${esc(f.path||f.id)}</div></div>`).join('')
  const html=`<div class="cd-hero"><small>EVANI LINK &nbsp; / &nbsp; CODEX</small>
    <h1>${esc(me?.name||'This computer')}</h1>
    <p>Run Codex on your main computer. Pair each other computer, then choose what it can share.</p>
    <code>Try asking Codex “Which of my computers are online?”</code></div>
    <div class="card"><h3>Access to this computer</h3>
    <p>To view it, enable screen sharing. For control, also enable keyboard and mouse sharing and tick your main computer. Then allow that computer below. Only open to jobs if you want to run work here.</p>
    <div class="row"><button class="btn primary" data-cx="add">Add computer</button>
    <button class="btn" data-cx="screens">Screens · ${cx.share?.sharing?'On':'Off'}</button>
    <button class="btn" data-cx="input">Keyboard &amp; mouse · ${cx.input?.enabled?'On':'Off'}</button>
    <button class="btn" data-cx="computers">Jobs · ${state.status?.open?.open?'Open':'Closed'}</button></div>
    <p class="muted small">Stop control anytime with ${esc(cx.input?.hotkey||'the release hotkey')} or the yellow banner. Screen sharing stays under your control.</p>
    </div>${cx.note?'<p role="status">'+esc(cx.note)+'</p>':''}
    <h2>Paired computers · ${state.peers.length}</h2><div class="grid">${rows||'<div class="card">No paired computers yet. Choose Add computer on both devices.</div>'}</div>
    ${files?'<h2>Recent file transfers</h2>'+files:''}`
  if(root.dataset.paint===html)return
  root.dataset.paint=html
  root.innerHTML=html
  root.querySelectorAll('[data-cx]').forEach(b=>b.onclick=()=>show(b.dataset.cx))
  root.querySelectorAll('[data-ask]').forEach(b=>b.onclick=()=>{cx.pending=b.dataset.ask;renderCodex()})
  root.querySelectorAll('[data-grant]').forEach(b=>b.onclick=()=>codexChange({op:'grant',peer:b.dataset.grant}))
  root.querySelectorAll('[data-cancel-grant]').forEach(b=>b.onclick=()=>{cx.pending='';renderCodex()})
}
setInterval(()=>{if(state.screen==='codex'||cx.session?.active)codexPoll()},1500)
document.querySelector('[data-screen="codex"]').addEventListener('click',codexPoll)
if(state.screen==='codex')renderCodex()
codexPoll()
