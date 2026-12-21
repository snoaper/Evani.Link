// Offline UI logic tests. No Tauri process, network, OS prompts or devices.
import test from 'node:test'
import assert from 'node:assert/strict'
import vm from 'node:vm'
import { readFileSync } from 'node:fs'

const ui = file => readFileSync(new URL('../crates/link-tray/ui/' + file, import.meta.url), 'utf8')
const home = [ui('home.js'),ui('home-quick.js'),ui('screen-audio.js')].join('\n')
const app = ui('app.js')
const esc = app.slice(app.indexOf('function esc('),app.indexOf('function gb('))

function fixture(local='macos', remote='windows') {
  const calls = []
  const saved = new Map()
  const peer = {id:'123456789',name:remote + ' computer',os:remote,link:'ready'}
  const status = {device:{os:local,name:'My computer'}}
  const input = {enabled:true, premium:true, capture_ready:true,
    peers:[{...peer,side:'left',allowed:true,sharing:{keyboard:true,clipboard:true}}]}
  const per = {peers:[{...peer,media:{camera:false,mic:false},devices:{}}],supports:{camera:true,mic:true}}
  const state = {status, peers:[peer],screen:'home'}
  const rows = {mic:{sharing:false,sources:[peer]}, camera:{sharing:false,sources:[peer],setup:local==='windows'?'not_set_up':'unsupported'}, peripherals:per}
  rows.micSetup={inputs:[{id:'usb',name:'USB <script>',system_default:true},{id:'line',name:'Desk mic'}],
    preferences:{input:null,follow:false,mouse:null,receive:null},installed:false,live:false,text:''}
  const actions = {}
  const node = {contains:()=>false,querySelectorAll:()=>[]}
  const received = {}
  const ctx=vm.createContext({
    localStorage:{ getItem:k=>saved.has(k)?saved.get(k):null, setItem:(k,v)=>saved.set(k,String(v)) },
    state, screens:{share:{sharing:false,sound:false}},viewer:{id:null},QUALITIES:[['best','Best quality'],['balanced','Balanced']],loadShare(){}, dismissed:new Set(), kvm:{input,clip:{peers:[]}},window:{addEventListener(){}},
    document:{activeElement:null},$:()=>node,show:screen=>{state.screen=screen},toast(){},
    async api(method,path,body) {
      if(method!=='GET')calls.push([path,body])
      if(path==='/v1/setup/keychain')return body.action==='combine'?'single':'separate'
      if(path==='/v1/peripherals/media'){
        if(actions.denied)throw new Error('Permission denied')
        per.peers.find(p=>p.id===body.id).media[body.device]=body.allowed
        rows[body.device].sharing=body.allowed
        return per
      }
      if(path==='/v1/camera/source'){
        rows.camera.virtual_camera={name:'Selected camera',state:'ready',source:{id:body.id}}
        return rows.camera
      }
      if(path==='/v1/input'){
        if(body?.share){
          const {device,allowed}=body.share
          if(device==='keyboard_mouse') {
            input.peers[0].allowed=allowed
            input.peers[0].sharing.keyboard=allowed
            input.enabled=allowed
          }
          else if(device==='control')input.peers[0].allowed=allowed
          else input.peers[0].sharing[device]=allowed
        }
        return input
      }
      if(path==='/v1/screen/share'){
        if(body) {
          const s=ctx.screens.share
          if(body.reconnect!==undefined)s.reconnect_to=body.reconnect?{id:body.to}:null
          Object.assign(s,{sharing:body.sharing,sound:body.sound,screen_to:body.sharing?{id:body.to || s.screen_to?.id}:null})
          if(s.reconnect_to)Object.assign(s,{reconnect_screen:s.sharing,reconnect_sound:s.sound,reconnect_speaker:!!s.sound_to})
        }
        return ctx.screens.share
      }
      if(path==='/v1/screen/sound'){
        const s=ctx.screens.share
        if(body.home) {
          const {device,here}=body.home
          s[device+'_here']=here
          s.audio_confirmed=true
          if(device==='output') {
            s.reconnect_speaker=!here
            s.sound_to=here?null:{id:peer.id}
            s.sound=!here && s.sharing
          } else rows.micSetup.preferences.receive=here?null:peer.id
          return s
        }
        s.sound_to=body.to?{id:body.to}:null
        if(!body.temporary)s.reconnect_speaker=!!body.to
        return s
      }
      if(path==='/v1/mic/setup'){
        if(body?.action==='choose')Object.assign(rows.micSetup.preferences,{input:body.input,follow:body.follow,mouse:body.mouse})
        if(body?.action==='receive')rows.micSetup.preferences.receive=body.source
        return rows.micSetup
      }
      if(path==='/v1/mic/outputs')return [{id:'headset',name:'Headphones'}]
      return rows[path.slice(4)]
    },
    TAURI:{core:{invoke:async (name,opts)=>{
      if(name==='receiving')return received
      if(name==='mac_input_choice' && opts.action==='status')return actions.macInput || null
      if(name==='mac_input_choice'){calls.push([name,opts]);return actions.changed}
      calls.push([name,opts])
      if(name==='start_media')received[opts.kind]=opts.id
      if(name==='stop_media')delete received[opts.kind]
    }}},
  })
  vm.runInContext(esc+home+'\nObject.assign(home,{loaded:true});globalThis.model=home',ctx)
  Object.assign(ctx.model,rows)
  const click=(action,toggle,on=false)=>ctx.homeClick({dataset:{home:action,toggle},getAttribute:()=>String(on)})
  return {ctx,model:ctx.model,click,view:()=>ctx.drawHome(),state,peer,input,per,actions,calls:()=>JSON.parse(JSON.stringify(calls))}
}

for (const local of ['windows','macos']) for (const remote of ['windows','macos']) {
  test(local+' receiving and lending to '+remote+' uses actual names and never grants on selection',async()=>{
    const f=fixture(local,remote)
    const html=f.view()
    assert.match(html,local==='macos'?/Share from this Mac/:/Share from this PC/)
    assert.match(html,remote==='macos'?/Use from Mac/:/Use from Windows PC/)
    assert.equal(html.match(/role="switch"/g).length,6)
    assert.equal(html.match(/class="home-gear"/g).length,3)
    assert.doesNotMatch(html,/data-toggle="resources"|data-home="prefs-(?:keyboard|clipboard|camera|resources)"|data-home="simplified"/)
    assert.match(html,/data-home="input">.*Arrange displays/)
    assert.equal(html.match(/aria-checked="true"/g).length,2)
    assert.match(html,/Connected/)
    await f.click('receive')
    assert.match(f.view(),/Open camera/)
    assert.match(f.view(),/Listen/)
    await f.click('calls')
    assert.match(f.view(),/Evani.Link Microphone/)
    assert.equal(f.view().includes('data-home="setup-camera"'),local==='windows')
    assert.deepEqual(f.calls(),[])
  })
}

test('camera, mic, sending keys, receiving control and clipboard make separate requests',async()=>{
  const f=fixture()
  f.view()
  await f.click(null,'mic')
  assert.deepEqual(f.calls(),[])
  f.model.micDraft.input='usb'
  await f.click('save-mic')
  assert.deepEqual(f.per.peers[0].media,{mic:true,camera:false})
  await f.click(null,'camera')
  await f.click(null,'mic',true)
  assert.deepEqual(f.per.peers[0].media,{mic:false,camera:true})
  await f.click(null,'keyboard',true)
  await f.click(null,'clipboard',true)
  await f.click('receive')
  await f.click(null,'control',true)
  const id=f.peer.id
  assert.deepEqual(f.calls(),[
    ['/v1/mic/setup',{action:'choose',input:'usb',follow:false,mouse:null}],
    ['/v1/peripherals/media',{id,device:'mic',allowed:true}],
    ['/v1/peripherals/media',{id,device:'camera',allowed:true}],
    ['/v1/peripherals/media',{id,device:'mic',allowed:false}],
    ...['keyboard','clipboard','control'].map(device=>['/v1/input',{share:{id,device,allowed:false}}]),
  ])
})

test('receiving mic requires a chosen output and stopping video leaves mic alone',async()=>{
  const f=fixture()
  f.view()
  await f.click('receive')
  await f.click('mic')
  await f.click('play')
  assert.match(f.view(),/Choose an output first/)
  assert.deepEqual(f.calls(),[])
  f.model.output='headset'
  await f.click('play')
  await f.click('camera')
  await f.click('stop-camera')
  assert.equal(f.model.receiving.mic,f.peer.id)
  assert.equal(f.model.receiving.camera,undefined)
  await f.click('stop-mic')
  assert.deepEqual(f.calls(),[
    ['start_media',{kind:'mic',id:f.peer.id,output:'headset'}],
    ['start_media',{kind:'camera',id:f.peer.id,output:null}],
    ['stop_media',{kind:'camera'}],['stop_media',{kind:'mic'}],
  ])
})

test('duplicate names stay distinct, names cannot add HTML, grants target the selected ID',async()=>{
  const f=fixture('windows','windows')
  f.peer.name='<b>Studio</b>'
  const second={...f.peer,id:'1234aa789'}
  f.state.peers.push(second)
  f.per.peers.push({...second,media:{camera:false,mic:false}})
  const html=f.view()
  assert.doesNotMatch(html,/<b>Studio/)
  assert.match(html,/123456/)
  assert.match(html,/1234AA/)
  f.model.peer=second.id
  await f.click(null,'camera')
  assert.equal(f.calls()[0][1].id,second.id)
  assert.equal(f.per.peers[0].media.camera,false)
})

test('denial stays off, disconnected or older agents do not trigger broad fallback grants',async()=>{
  const f=fixture()
  f.view()
  f.actions.denied=true
  await f.click(null,'camera')
  assert.match(f.view(),/Permission denied/)
  assert.equal(f.per.peers[0].media.camera,false)
  f.peer.link='not_linked'
  assert.match(f.view(),/Offline/)
  delete f.per.peers[0].media
  assert.match(f.view(),/data-toggle="camera" disabled/)
  f.state.peers=[]
  assert.match(f.view(),/Connect another computer/)
  assert.equal(f.calls().length,1)
})

test('a late camera event cannot select or enable a different peer',async()=>{
  const f=fixture()
  f.view()
  f.model.peer='former-peer'
  await f.click(null,'mic')
  assert.deepEqual(f.calls(),[])
  f.model.camera.sources=[]
  f.view()
  await f.click('receive')
  await f.click('camera')
  assert.deepEqual(f.calls(),[])
  assert.match(f.view(),/no longer sharing/)
})

test('the first screen is Home and the camera window can only pull images or report a failed preview',()=>{
  const index=ui('index.html')
  assert.match(index,/id="screen-home" class="screen on"/)
  assert.match(index,/id="more"/)
  assert.match(index,/data-screen="add"/)
  assert.match(app,/location.hash \|\| '#home'/)
  // Simplified reads the grants first and writes only the narrow switches.
  assert.doesNotMatch(home,/['"]PUT['"]\s*,\s*['"]\/v1\/peripherals['"]/ )
  assert.deepEqual([...ui('camera.js').matchAll(/\.invoke\('([^']+)'/g)].map(m=>m[1]),['camera_frame','preview_failed'])
  assert.doesNotMatch(ui('camera.html'),/<input|<button|<iframe|https?:/)
})

test('Mac Keychain consolidation needs an explicit choice and is offered only once',async()=>{
  const f=fixture()
  f.model.keychain='separate'
  assert.doesNotMatch(f.view(),/Use one Keychain item/)
  assert.match(f.ctx.keychainCard(),/Use one Keychain item/)
  assert.deepEqual(f.calls(),[])
  await f.ctx.keychainAction('combine')
  await f.ctx.keychainAction('combine')
  assert.deepEqual(f.calls(),[['/v1/setup/keychain',{action:'combine'}]])
  assert.doesNotMatch(f.view(),/Use one Keychain item/)
  assert.equal(f.ctx.keychainCard(),'')
  const windows=fixture('windows')
  windows.model.keychain='separate'
  await windows.ctx.keychainAction('combine')
  assert.deepEqual(windows.calls(),[])
})

test('Windows call setup picks by paired ID only when asked and never switches on browsing', async () => {
  const f=fixture('windows','windows')
  f.model.camera.setup='ready'
  f.model.camera.virtual_camera={name:'Wrong camera',state:'ready',source:{...f.peer,id:'other'}}
  f.view()
  await f.click('receive')
  await f.click('calls')
  assert.match(f.view(),/Use for calls/)
  assert.doesNotMatch(f.view(),/Wrong camera/)
  assert.deepEqual(f.calls(),[])
  await f.click('select-camera')
  assert.deepEqual(f.calls(),[['/v1/camera/source',{id:f.peer.id}]])
  assert.match(f.view(),/Selected camera/)
  assert.doesNotMatch(f.view(),/Use for calls/)
  const mac=fixture('macos','macos')
  mac.view()
  await mac.click('select-camera')
  await mac.click('setup-camera')
  assert.deepEqual(mac.calls(),[])
})

test('all scripts on each page share a valid namespace',()=>{
  for(const name of ['index.html','camera.html','privacy.html','remote.html','notice.html']) {
    const scripts=[...ui(name).matchAll(/<script[^>]+src="([^"]+)"/g)].map(m=>ui(m[1]))
    assert.ok(scripts.length>0)
    new vm.Script(scripts.join('\n;\n'),{filename:name})
  }
})

test('camera decode failure releases the image and stops the native stream',async()=>{
  const calls=[],freed=[]
  const img={hidden:true,removeAttribute(){},async decode(){throw new Error('bad frame')}}
  const status={}
  const ctx=vm.createContext({
    window:{addEventListener(){},__TAURI__:{core:{invoke:async name=>{
      calls.push(name)
      return new Uint8Array([0])
    }}}},
    document:{querySelector:selector=>selector==='img'?img:status},Blob,
    URL:{createObjectURL:()=>'blob:local-picture',revokeObjectURL:url=>freed.push(url)},
  })
  await vm.runInContext(ui('camera.js'),ctx)
  assert.deepEqual(calls,['camera_frame','preview_failed'])
  assert.deepEqual(freed,['blob:local-picture'])
  assert.equal(img.hidden,true)
  assert.equal(status.textContent,'Camera stopped.')
})

test('capture notice has separate Stop buttons, resists stale state and never requests grants',async()=>{
  const calls=[]
  let receive
  const el=()=>({
    children:[],attributes:{},
    append(...items){this.children.push(...items)},
    replaceChildren(){this.children=[]},
    setAttribute(k,v){this.attributes[k]=v},
  })
  const main=el()
  const mic={name:'PC',id:'00112233'},camera={name:'PC',id:'33445566'}
  const ctx=vm.createContext({
    document:{querySelector:()=>main,createElement:el},
    window:{__TAURI__:{
      core:{invoke:async (name,opts)=>{
        if(name==='active_captures'){
          receive({payload:{mic,camera}})
          return {}
        }
        calls.push([name,opts])
      }},
      event:{listen:async (name,fn)=>{assert.equal(name,'capture-update');receive=fn}},
    }},
  })
  await vm.runInContext(ui('privacy.js'),ctx)
  assert.equal(main.children.length,2)
  const buttons=main.children.map(r=>r.children[1])
  assert.match(buttons[0].attributes['aria-label'],/microphone.*001122/)
  assert.match(buttons[1].attributes['aria-label'],/camera.*334455/)
  assert.deepEqual(calls,[])
  await buttons[1].onclick()
  receive({payload:{mic}})
  assert.equal(main.children.length,1)
  await main.children[0].children[1].onclick()
  assert.deepEqual(JSON.parse(JSON.stringify(calls)),[
    ['stop_sharing',{kind:'camera',id:camera.id}],
    ['stop_sharing',{kind:'mic',id:mic.id}],
  ])
})

for (const platform of ['macos','windows']) {
  test(platform+' microphone waits for a physical choice and Cancel never grants',async()=>{
    const f=fixture(platform,platform)
    f.view()
    await f.click(null,'mic')
    assert.match(f.view(),/Which microphone/)
    assert.match(f.view(),/data-home="save-mic" disabled/)
    assert.doesNotMatch(f.view(),/<script>/)
    await f.click('save-mic')
    assert.doesNotMatch(f.view(),/Follow mouse|data-home="both-mic"|Mouse connected to/)
    await f.click('dismiss-mic')
    assert.deepEqual(f.calls(),[])
    // A previous Follow mouse choice is retained until explicitly changed.
    f.model.micSetup.preferences.follow=true
    await f.click(null,'mic')
    f.model.micDraft.input='usb'
    assert.match(f.view(),/Stop following the mouse/)
    assert.match(f.view(),/Mouse connected to/)
    assert.match(f.view(),/data-home="setup-mic"/)
    await f.click('setup-mic')
    assert.deepEqual(f.calls(),[['setup_microphone',null]])
    f.model.micSetup.installed=true
    f.model.micDraft.mouse=f.peer.id
    await f.click('save-mic')
    assert.deepEqual(f.calls().slice(1),[
      ['/v1/mic/setup',{action:'choose',input:'usb',follow:true,mouse:f.peer.id}],
      ['/v1/peripherals/media',{id:f.peer.id,device:'mic',allowed:true}]
    ])
    await f.click('choose-mic')
    assert.equal(f.model.micDraft.input,'usb')
    await f.click('both-mic')
    await f.click('save-mic')
    assert.deepEqual(f.calls().at(-1),['/v1/mic/setup',{action:'choose',input:'usb',follow:false,mouse:null}])
  })

  test(platform+' app switch uses only the saved peer, survives disconnect and never opens playback',async()=>{
    const f=fixture(platform,platform)
    f.view()
    await f.click('receive')
    await f.click(null,'use-mic')
    assert.match(f.view(),/Set up microphone/)
    assert.deepEqual(f.calls(),[])
    f.model.micSetup.installed=true
    await f.click('check-mic')
    assert.match(f.view(),/Use mic from/)
    assert.deepEqual(f.calls(),[])
    await f.click('enable-mic')
    f.model.mic.sources=[]
    assert.match(f.view(),/aria-checked="true" data-toggle="use-mic"/)
    await f.click(null,'use-mic',true)
    assert.deepEqual(f.calls(),[
      ['/v1/mic/setup',{action:'receive',source:f.peer.id}],
      ['/v1/mic/setup',{action:'receive',source:null}]
    ])
  })
}

test('returning from installer and cancelling an in-flight choice never grants to a new peer',async()=>{
  const f=fixture()
  f.view()
  await f.click(null,'mic')
  f.model.micDraft.input='usb'
  const original=f.ctx.api
  let finish
  f.ctx.api=(method,path,body)=>method==='PUT' && path==='/v1/mic/setup'?
     new Promise(resolve=>{finish=()=>resolve(f.model.micSetup)}):original(method,path,body)
  const wait=f.click('save-mic')
  await f.click('dismiss-mic')
  finish()
  await wait
  assert.deepEqual(f.calls(),[])
  assert.equal(f.per.peers[0].media.mic,false)
})

test('app routing never falls back to speakers, downloads, or an external installer',()=>{
  assert.doesNotMatch(home,/blackhole|vb-cable|https:\/\/|callCable|OBS Virtual/i)
})

test('cancelling an outstanding permission sends a denial and discards late UI success',async()=>{
  const f=fixture()
  f.view()
  const original=f.ctx.api
  let resolve
  f.ctx.api=(method,path,body)=>{
    if(path==='/v1/peripherals/media' && body.allowed) return new Promise(r=>{resolve=r})
    return original(method,path,body)
  }
  const pending=f.click(null,'camera')
  assert.match(f.view(),/data-home="cancel-camera"/)
  await f.click('cancel-camera')
  assert.deepEqual(f.calls(),[['/v1/peripherals/media',{id:f.peer.id,device:'camera',allowed:false}]])
  resolve({peers:[{...f.peer,media:{camera:true}}]})
  await pending
  assert.equal(f.model.peripherals.peers[0].media.camera,false)
  assert.doesNotMatch(f.view(),/cancel-camera/)
})

test('Windows without the signed driver offers sharing and preview but never launches setup', async () => {
  const f = fixture('windows', 'macos')
  f.view()
  f.model.micSetup.can_install = false
  await f.click('receive')
  await f.click(null, 'use-mic')
  assert.match(f.view(), /Microsoft-signed/)
  assert.match(f.view(), /Listen/)
  assert.doesNotMatch(f.view(), /data-home="setup-mic"|https?:/)
  await f.click('setup-mic')
  await f.click('send')
  f.model.micSetup.preferences.follow=true
  await f.click(null, 'mic')
  f.model.micDraft.input = 'usb'
  assert.match(f.view(), /Stop following the mouse/)
  assert.match(f.view(), /data-home="save-mic" disabled/)
  assert.deepEqual(f.calls(), [])
  await f.click('both-mic')
  await f.click('save-mic')
  assert.equal(f.per.peers[0].media.mic, true)
})

test('Codex dictation setup changes the Mac default only on request and offers explicit undo', async () => {
  const f = fixture('macos','windows')
  f.view()
  f.model.micSetup.installed = true
  f.actions.macInput = {current:2, name:'Desk <USB>', selected:false}
  f.actions.changed = {current:9, name:'Evani.Link Microphone', selected:true,restore:'Desk <USB>'}
  await f.click('receive')
  await f.click(null,'use-mic')
  assert.match(f.view(), /Use Evani.Link as Mac default input/)
  assert.match(f.view(), /Desk &lt;USB&gt;/)
  assert.doesNotMatch(f.view(), /Desk <USB>/)
  assert.deepEqual(f.calls(),[['/v1/mic/setup',{action:'receive',source:f.peer.id}]])
  await f.click('default-input')
  assert.match(f.view(), /Switch back to Desk &lt;USB&gt;/)
  assert.deepEqual(f.calls().at(-1),['mac_input_choice',{action:'use',expected:2,id:f.peer.id}])
  await f.click('default-input')
  assert.equal(f.calls().length,2)
  f.actions.macInput=f.actions.changed
  await f.click(null,'use-mic',true)
  assert.match(f.view(),/Apps will hear silence/)
  assert.deepEqual(f.calls().at(-1),['/v1/mic/setup',{action:'receive',source:null}])
  f.actions.changed={current:2,name:'Desk <USB>',selected:false}
  await f.click('restore-input')
  assert.deepEqual(f.calls().at(-1),['mac_input_choice',{action:'restore',expected:9}])
  assert.doesNotMatch(f.view(),/Switch back to/)
})

test('no change to audio defaults on Windows, another peer, loss of a source or a stale panel',async()=>{
  for (const os of ['windows','macos']) {
    const f=fixture(os,'macos')
    f.view()
    f.model.micSetup.installed=true
    f.actions.macInput={current:4,name:'Mic',selected:false}
    await f.click('receive')
    await f.click(null,'use-mic')
    if(os==='windows') {
      assert.doesNotMatch(f.view(),/Mac default input/)
      await f.click('default-input')
    } else {
      f.model.mic.sources=[]
      await f.click('default-input')
      f.model.mic.sources=[f.peer]
      f.model.micSetup.preferences.receive='other'
      await f.click('default-input')
      f.model.micSetup.preferences.receive=f.peer.id
      await f.click('send')
      await f.click('default-input')
    }
    assert.equal(f.calls().length,1)
  }
})

test('network scope is explicit even on a direct connection and never enables internet linking', async () => {
  const calls = []
  const ctx=vm.createContext({
    state:{settings:{link_scope:'internet',direct_only:true}}, render(){}, toast(){}, act:fn=>fn(),
    api:async (method,path,patch)=>{
      calls.push([method,path,JSON.parse(JSON.stringify(patch))])
      return {...ctx.state.settings,...patch}
    }
  })
  vm.runInContext(app.slice(app.indexOf('function connectionScope('),app.indexOf('function renderSettings(')),ctx)
  assert.match(ctx.connectionScope(ctx.state.settings),/Over the internet is on/)
  assert.match(ctx.connectionScope(ctx.state.settings),/Use same network only/)
  for(const scope of [undefined, 'unknown', '<script>']){
    const text=ctx.connectionScope({link_scope:scope,direct_only:true})
    assert.match(text,/unavailable/)
    assert.doesNotMatch(text,/button|<script>|Same network only/)
  }
  assert.equal(calls.length,0)
  await ctx.restrictToLocalNetwork()
  assert.deepEqual(calls,[['PUT','/v1/settings',{link_scope:'local'}]])
  assert.equal(ctx.state.settings.direct_only,true)
  const local=ctx.connectionScope(ctx.state.settings)
  assert.match(local,/Same network only/)
  assert.doesNotMatch(local,/button/)
  ctx.state.settings={link_scope:'internet'}
  ctx.act=async()=>null
  await ctx.restrictToLocalNetwork()
  assert.equal(ctx.state.settings.link_scope,'internet')
})

test('Settings exposes the active network policy before advanced connection choices', async () => {
  const panel = { querySelector:()=>null }
  const controls = new Map()
  const $ = id => {
    if (id === '#screen-settings') return panel
    if (id === '#s-local-only' && !panel.innerHTML.includes('id="s-local-only"')) return null
    if (!controls.has(id)) controls.set(id, {})
    return controls.get(id)
  }
  const state = {
    settings:{ link_scope:'internet', direct_only:true, introductions:{choice:'built_in'} },
    status:{ open:{ open:true, conditions:{ ask_each_job:true } } },
  }
  const ctx=vm.createContext({
    $, state, keychainCard:()=>'', act:fn=>fn(), toast(){}, render:()=>ctx.renderSettings(),
    api:async (method,path,patch)=>({ ...state.settings, ...patch }),
  })
  vm.runInContext(esc + app.slice(app.indexOf('function connectionScope('),app.indexOf('let licences = null')),ctx)
  ctx.renderSettings()
  assert.match(panel.innerHTML,/Over the internet is on/)
  assert.match(panel.innerHTML,/id="s-direct" checked/)
  assert.match(panel.innerHTML,/id="o-ask" checked/)
  await $('#s-local-only').onclick()
  assert.match(panel.innerHTML,/Same network only/)
  assert.equal($('#s-local-only'), null)
  assert.doesNotMatch(panel.innerHTML,/id="s-(?:direct|relay|intro|servers)"|Simplified|Use the same saved logins/)
  assert.equal(state.settings.direct_only,true)
  assert.equal(panel.innerHTML.match(/class="settings-group"/g).length,4)
  assert.match(panel.innerHTML,/Background jobs/)
  assert.match(panel.innerHTML,/id="o-ask" checked/)
  assert.doesNotMatch(panel.innerHTML,/<details open/)
})

test('Home settings save without sharing, then toggles reuse the saved choices',async()=>{
  const f=fixture()
  f.view()
  const store=new Map()
  f.ctx.localStorage={getItem:k=>store.get(k)??null,setItem:(k,v)=>store.set(k,v)}
  await f.click('prefs-mic')
  f.model.micDraft.input='usb'
  await f.click('save-mic')
  assert.deepEqual(f.per.peers[0].media,{mic:false,camera:false})
  assert.equal(f.model.micSetup.preferences.input,'usb')
  await f.click(null,'mic')
  assert.equal(f.per.peers[0].media.mic,true)
  await f.click(null,'mic',true)
  await f.click(null,'mic')
  assert.equal(f.calls().filter(([path])=>path==='/v1/mic/setup').length,1)
  const changes=[]
  const limits={ask_each_job:true,max_jobs:2}
  f.state.status.open={open:false,conditions:limits}
  f.ctx.api=async(_,path,body)=>{
    changes.push([path,JSON.parse(JSON.stringify(body))])
    if(path==='/v1/open')return {...body,conditions:limits}
    return {...body,screen_to:body.to?f.peer:null}
  }
  f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
  await f.click('prefs-screen')
  await f.ctx.quickDefault({id:'home-screen-default',checked:false})
  assert.deepEqual(changes,[])
  await f.click(null,'share-screen')
  await f.click(null,'share-screen',true)
  await f.click(null,'share-screen')
  assert.doesNotMatch(f.view(),/data-toggle="resources"|data-home="prefs-resources"/)
  const start=['/v1/screen/share',{sharing:true,to:f.peer.id,sound:false}]
  assert.deepEqual(changes,[start,['/v1/screen/share',{sharing:false}],start])
  assert.equal(f.state.status.open.conditions,limits)
  assert.equal(f.state.status.open.open,false)
})

test('Idle native audio status respects saved mute, and a speaker session cannot overwrite it',async()=>{
  const f=fixture()
  f.view()
  const store=new Map()
  f.ctx.localStorage={getItem:k=>store.get(k)??null,setItem:(k,v)=>store.set(k,v)}
  const id=f.peer.id
  f.ctx.TAURI.core.invoke=async(_,opts)=>({id,muted:opts.action==='mute',viewing:false,standalone:opts.action==='listen'})
  await f.ctx.controlScreenAudio(id,'mute')
  await f.ctx.controlScreenAudio(id,'status')
  assert.equal(f.ctx.monitorMuted(id),true)
  await f.ctx.controlScreenAudio(id,'listen')
  assert.equal(f.ctx.monitorMuted(id),false)
  await f.ctx.controlScreenAudio(id,'stop')
  assert.equal(f.ctx.monitorMuted(id),true)
  assert.equal(f.ctx.monitorMuted('another'),false)
  await f.ctx.controlScreenAudio(id,'unmute')
  assert.equal(f.ctx.monitorMuted(id),false)
})

test('The speaker cog remembers one receiver output without opening audio or changing other defaults', async()=>{
  const f=fixture()
  const store=new Map()
  f.ctx.localStorage={getItem:k=>store.get(k)??null,setItem:(k,v)=>store.set(k,v)}
  f.view()
  await f.click('receive')
  await f.click('prefs-sound')
  assert.match(f.view(),/Headphones/)
  assert.deepEqual(f.calls(),[])
  await f.ctx.quickDefault({id:'home-speakers',value:'headset'})
  const id=f.peer.id
  assert.deepEqual(f.calls(),[['screen_audio',{id,action:'output',output:'headset'}]])
  assert.equal(f.ctx.speakerOutput(id),'headset')
  assert.equal(f.ctx.speakerOutput('someone-else'),'')
  await f.click('prefs-sound')
  await f.click('prefs-sound')
  assert.match(f.view(),/value="headset" selected/)
  await f.click(null,'play-sound')
  assert.deepEqual(f.calls()[1],['screen_audio',{id,action:'listen',output:'headset'}])
  f.model.speakerOutputs=[]
  assert.match(f.view(),/Saved speakers unavailable/)
  await f.ctx.quickDefault({id:'home-speakers',value:''})
  assert.equal(f.ctx.speakerOutput(id),'')
  assert.equal(f.model.micSetup.preferences.receive,null)
})

test('Computer sound reports a grant, a quiet connection, real audio and a capture failure separately',async()=>{
  const f=fixture('windows','macos')
  const share=f.ctx.screens.share
  share.sound_to=f.peer
  const forPeer=phase=>{ share.sound_status={[f.peer.id]:phase};return f.view() }
  assert.match(f.view(),/Ready for Mac · Turn on Computer sound there/)
  assert.doesNotMatch(f.view(),/Sending audio/)
  assert.match(forPeer('opening'),/Opening this computer/)
  assert.match(forPeer('quiet'),/Mac connected · Waiting for sound/)
  assert.match(forPeer('sending'),/Sending audio to Mac/)
  assert.match(forPeer('unavailable'),/Audio capture failed/)
  share.sound_status={other:'sending'}
  assert.doesNotMatch(f.view(),/Sending audio/)
  f.peer.link='offline'
  assert.match(f.view(),/Waiting for Mac to reconnect/)
  assert.deepEqual(f.calls(),[])
})

test('Simplified targets this pairing and never grants Codex or changes job approvals', async()=>{
  const f=fixture()
  f.ctx.onScreenEvent=()=>{}
  const i=f.input.peers[0]
  i.allowed=false
  i.sharing={keyboard:false,clipboard:false}
  assert.match(f.view(),/data-home="connect"/)
  assert.doesNotMatch(f.view(),/Enable all|data-home="simplified"/)
  assert.deepEqual(f.calls(),[])
  await f.ctx.simplified(f.peer.id,true)
  assert.equal(f.model.error,'')
  const writes=f.calls()
  assert.deepEqual(writes.map(([path])=>path),[
    '/v1/input','/v1/input','/v1/screen/share','/v1/peripherals/media','/v1/mic/setup','/v1/peripherals/media'
  ])
  assert.deepEqual(writes.slice(0,2).map(([,b])=>b.share.device),['keyboard_mouse','clipboard'])
  assert.ok(writes.every(([path,b])=>path==='/v1/mic/setup'||(b.share?.id || b.to || b.id)===f.peer.id))
  assert.doesNotMatch(f.view(),/Enable all|data-home="simplified"/)
  assert.equal(f.ctx.screens.share.reconnect_to.id,f.peer.id)
})

test('Simplified leaves other viewers alone and does not apply to a stale selection',async()=>{
  const f=fixture()
  f.view()
  f.ctx.screens.share={sharing:true,screen_to:{id:'different'}}
  await f.ctx.simplified(f.peer.id)
  assert.match(f.model.error,/previous screen/)
  assert.deepEqual(f.calls(),[])
  f.ctx.screens.share={sharing:false}
  await f.ctx.simplified('other')
  assert.deepEqual(f.calls(),[])
})

test('Simplified reports partial grants and does not replay a denial on redraw',async()=>{
  const f=fixture()
  f.view()
  f.ctx.onScreenEvent=()=>{}
  f.actions.denied=true
  await f.ctx.simplified(f.peer.id)
  assert.match(f.model.error,/Permission denied/)
  const before=f.calls()
  f.view()
  assert.deepEqual(f.calls(),before)
})

test('The Mac plays both computers continuously with either mouse, without routing its audio back',async()=>{
  for (const [local,remote] of [['windows','macos'],['macos','windows']]){
    const f=fixture(local,remote)
    f.view()
    const id=f.peer.id
    f.input.peers[0].place='home'
    f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
    const actions=[]
    let playing=false
    f.ctx.TAURI.core.invoke=async (name,{action})=>{
      if(name!=='screen_audio')return
      actions.push(action)
      if(action==='listen')playing=true
      if(action==='stop')playing=false
      return {id,status:playing?'playing':'off',standalone:playing,viewing:false,muted:false}
    }
    await f.ctx.simplified(id,true)
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(f.model.error,'')
    assert.equal(f.model.micSetup.preferences.follow,false)
    const pc=local==='windows'
    assert.equal(!!f.ctx.screens.share.reconnect_speaker,pc)
    assert.equal(playing,!pc)
    const before=f.calls()
    for(const mode of ['controlled','ready','controlling','ready','controlled']){
      f.input.mode=mode
      f.input.other=mode==='ready'?null:{id}
      f.ctx.restoreHomeSound()
      await new Promise(resolve=>setImmediate(resolve))
    }
    assert.deepEqual(f.calls(),before)
    assert.deepEqual(actions,pc?[]:['status','listen'])
    assert.equal(playing,!pc)
    assert.equal(f.ctx.screens.share.output_here,!pc)
    f.model.advanced=false
    const selected=pc?'there':'here'
    assert.match(f.view(),new RegExp('id="owner-output-'+selected+'"[^>]*aria-pressed="true"'))
    assert.doesNotMatch(f.view(),/Sound follows/)
    assert.ok(!f.calls().some(([k,v])=>k==='/v1/screen/sound' && v.temporary))
  }
})

test('Upgrading an approved Mac sound session resumes reception without a mouse move and respects Stop',async()=>{
  const f=fixture('macos','windows')
  const id=f.peer.id
  f.view()
  f.input.peers[0].place='home'
  Object.assign(f.ctx.screens.share,{reconnect_to:{id},reconnect_sound:true,reconnect_screen:true})
  const actions=[]
  let playing=false
  f.ctx.TAURI.core.invoke=async(name,{action})=>{
    if(name!=='screen_audio')return
    actions.push(action)
    if(action==='listen')playing=true
    if(action==='stop')playing=false
    return {id,status:playing?'playing':'off',standalone:playing,viewing:false,muted:false}
  }
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.deepEqual(actions,['status','listen'])
  await f.click(null,'play-sound',true)
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.deepEqual(actions,['status','listen','stop'])
  assert.equal(playing,false)
})

test('One keyboard and mouse switch sets both directions and keeps the clipboard separate',async()=>{
  const f=fixture('windows','macos')
  const id=f.peer.id
  f.input.peers[0].place='home'
  f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
  f.view()
  await f.click('advanced')
  assert.match(f.view(),/aria-checked="true" data-toggle="keyboard_mouse"/)
  await f.click(null,'keyboard_mouse',true)
  assert.equal(f.input.peers[0].allowed,false)
  assert.equal(f.input.peers[0].sharing.keyboard,false)
  assert.equal(f.input.peers[0].sharing.clipboard,true)
  assert.deepEqual(f.calls().filter(([path])=>path==='/v1/input'),[['/v1/input',{share:{id,device:'keyboard_mouse',allowed:false}}]])
  await f.click('receive')
  assert.match(f.view(),/aria-checked="false" data-toggle="keyboard_mouse"/)
  await f.click(null,'keyboard_mouse')
  assert.equal(f.input.peers[0].allowed,true)
  assert.equal(f.input.peers[0].sharing.keyboard,true)
  assert.equal(f.ctx.readChoices(id).control,true)
  assert.equal(f.ctx.readChoices(id).keyboard,true)
})

test('Paired updates show the reported build and offer a request only to an eligible receiver', () => {
  const block = app.slice(app.indexOf('function pairedReleaseRows('), app.indexOf('function renderSettings('))
  const rows = vm.runInNewContext(esc + block + '\npairedReleaseRows')
  const peer = {id:'a'.repeat(64), name:'Office <Mac>'}
  const text = 'Ready for a signed update.'
  const ready = rows([{peer, update:'ready', version:'0.7.15', text}])
  assert.match(ready, /Office &lt;Mac&gt; · 0\.7\.15/)
  assert.match(ready, /data-update-peer="a{64}"/)
  assert.doesNotMatch(ready, /<Mac>/)
  for(const update of ['current','requested','checking','waiting','installing','local_only','approval_required',undefined]){
    const html = rows([{peer,update,version:'0.7.0',text:'Check <settings>'}])
    assert.doesNotMatch(html, /data-update-peer|<settings>/)
    if(!update) assert.doesNotMatch(html,/0\.7\.0/)
  }
})


test('Connect remembers only the exact Advanced selections on this pairing',async()=>{
  const f=fixture('windows','macos')
  const id=f.peer.id
  f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
  f.input.peers[0].place='home'
  f.peer.paired_unix=32
  const press=home=>f.ctx.homeClick({dataset:{home,target:id}})
  assert.match(f.view(),/Connect to Mac/)
  assert.match(f.view(),/id="home-advanced" hidden/)
  assert.deepEqual(f.calls(),[])
  await press('advanced')
  assert.doesNotMatch(f.view(),/id="home-advanced" hidden/)
  await f.click(null,'keyboard',true)
  await f.click(null,'send-sound')
  assert.equal(f.ctx.screens.share.reconnect_to.id,id)
  assert.equal(f.ctx.screens.share.sound_to.id,id)
  assert.equal(f.ctx.screens.share.sharing,false)
  await press('advanced')
  await press('disconnect')
  assert.equal(f.model.error,'')
  assert.equal(f.ctx.screens.share.reconnect_to,null)
  assert.equal(f.ctx.screens.share.sound_to,null)
  assert.match(f.view(),/last Advanced settings/)
  await press('advanced')
  assert.match(f.view(),/Saved for the next connection/)
  assert.match(f.view(),/aria-checked="true" data-toggle="send-sound"/)
  assert.match(f.view(),/aria-checked="false" data-toggle="camera"/)
  const idle=f.calls().length
  await f.click(null,'camera')
  assert.equal(f.ctx.readChoices(id).camera,true)
  await f.click(null,'camera',true)
  assert.equal(f.ctx.readChoices(id).camera,false)
  assert.equal(f.calls().length,idle,'editing a disconnected selection did not activate any device')
  await press('advanced')
  const before=f.calls().length
  await press('connect')
  assert.equal(f.model.error,'')
  assert.equal(f.ctx.screens.share.sharing,false)
  assert.equal(f.ctx.screens.share.sound_to.id,id)
  assert.equal(f.input.peers[0].sharing.keyboard,false)
  assert.equal(f.input.peers[0].sharing.clipboard,true)
  const writes=f.calls().slice(before)
  assert.ok(!writes.some(([p,b])=>p==='/v1/peripherals/media' || b.share?.device==='keyboard' ||
    p==='/v1/mic/setup'||p==='/v1/open'||p==='/v1/input/codex'))
  assert.ok(writes.some(([p,b])=>p==='/v1/screen/share' && b.sharing===false && b.reconnect===true))
  assert.equal(f.ctx.readChoices(id).speaker,true)
  f.peer.paired_unix++
  assert.equal(f.ctx.readChoices(id),null)
})

test('Dropped speaker connections restore once and remain muted or stopped by choice',async()=>{
  const f=fixture('macos','windows')
  const id=f.peer.id
  f.input.peers[0].place='home'
  f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
  f.view()
  const actions=[]
  let playing=false
  f.ctx.TAURI.core.invoke=async (name,{action})=>{
    if(name!=='screen_audio')return
    actions.push(action)
    if(action==='listen')playing=true
    if(action==='stop')playing=false
    return {id,status:playing?'playing':'off',standalone:playing,viewing:false,muted:false}
  }
  f.ctx.rememberAudio(id,'listen',true)
  f.peer.link='reconnecting'
  f.ctx.restoreHomeSound()
  assert.equal(actions.length,0)
  f.peer.link='ready'
  f.ctx.restoreHomeSound()
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.deepEqual(actions,['status','listen'])
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.deepEqual(actions,['status','listen'])
  await f.click(null,'play-sound',true)
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.deepEqual(actions,['status','listen','stop'])
  f.ctx.rememberAudio(id,'listen',true)
  f.ctx.screenPreference('muted.'+id,false,true)
  f.ctx.restoreHomeSound()
  await new Promise(resolve=>setImmediate(resolve))
  assert.equal(playing,false)
  f.ctx.screenPreference('muted.'+id,false,false)
  f.input.peers[0].place='internet'
  f.ctx.restoreHomeSound()
  assert.equal(playing,false)
})

test('Simple Home keeps two independent audio choices on the selected pair',async()=>{
  for(const [local,remote] of [['windows','macos'],['macos','windows'],['windows','windows'],['macos','macos']]){
    const f=fixture(local,remote)
    f.input.peers[0].place='home'
    const id=f.peer.id
    f.ctx.onScreenEvent=e=>{f.ctx.screens.share=e.share}
    f.model.advanced=false
    f.view()
    const select=(device,here,target=id)=>f.ctx.homeClick({dataset:{home:'audio-owner',device,here:String(here),target}})
    assert.match(f.view(),/Play sound on/)
    assert.match(f.view(),/Use microphone from/)
    assert.equal(f.view().match(/class="owner-choice"/g).length,4)
    await select('output',false)
    await select('microphone',true)
    assert.deepEqual(f.calls(),[])
    await f.ctx.simplified(id,true)
    assert.equal(f.model.error,'')
    assert.equal(f.ctx.screens.share.output_here,false)
    assert.equal(f.ctx.screens.share.microphone_here,true)
    await select('output',true)
    assert.equal(f.ctx.screens.share.microphone_here,true)
    assert.equal(f.ctx.screens.share.output_here,true)
    assert.equal(f.ctx.speakerOutput(id),'')
    await select('microphone',false)
    assert.equal(f.ctx.screens.share.microphone_here,false)
    assert.equal(f.ctx.screens.share.output_here,true)
    const n=f.calls().length
    await select('output',false,'stale')
    assert.equal(f.calls().length,n)
    assert.equal(f.ctx.screens.share.output_here,true)
  }
})

test('Advanced shows the shared switches once and preserves the Home choices when browsing',async()=>{
  for(const local of ['windows','macos']) {
    const f=fixture(local,local==='windows'?'macos':'windows')
    const here=local==='macos'
    const id=f.peer.id
    f.input.peers[0].place='home'
    Object.assign(f.ctx.screens.share,{reconnect_to:{id},sharing:true,screen_to:{id},
      sound:!here,sound_to:here?null:{id},output_here:here,microphone_here:!here,audio_confirmed:true})
    const before=JSON.stringify(f.ctx.screens.share)
    f.view()
    await f.click('advanced')
    for(const direction of ['send','receive']) {
      await f.click(direction)
      const html=f.view()
      assert.equal(html.match(/data-toggle="keyboard_mouse"/g).length,1)
      assert.equal(html.match(/data-toggle="(?:send|play)-sound"/g).length,1)
      assert.ok(html.indexOf('data-toggle="keyboard_mouse"') < html.indexOf('aria-label="Sharing direction"'))
      assert.ok(html.indexOf('Computer sound') < html.indexOf('aria-label="Sharing direction"'))
      assert.doesNotMatch(html,/Enable all|home-mac-speakers|data-toggle="resources"|prefs-camera|prefs-clipboard/)
      await f.click('prefs-screen')
      assert.doesNotMatch(f.view(),/home-screen-default|home-monitor-default/)
      assert.match(f.view(),direction==='send'?/home-quality/:/Open Screens/)
      await f.click('prefs-screen')
    }
    await f.click('advanced')
    assert.match(f.view(),/Play sound on/)
    assert.equal(JSON.stringify(f.ctx.screens.share),before)
    assert.deepEqual(f.calls(),[])
  }
})

test('Unmanaged screen sound and independent speaker controls remain available',async()=>{
  const f=fixture('windows','macos')
  f.view()
  await f.click('advanced')
  await f.click('prefs-screen')
  assert.match(f.view(),/home-screen-default/)
  await f.click('prefs-sound')
  assert.match(f.view(),/data-home="send-speaker"/)
  await f.click('receive')
  await f.click('prefs-screen')
  assert.match(f.view(),/home-monitor-default/)
  await f.click('prefs-sound')
  assert.match(f.view(),/home-speakers/)
  assert.deepEqual(f.calls(),[])
})

test('Saving background settings only writes changes from the requested group',async()=>{
  const fields=new Map()
  const $=id=>{
    if(!fields.has(id))fields.set(id,{value:'',defaultValue:'',checked:false,defaultChecked:false})
    return fields.get(id)
  }
  const main=$('#screen-settings')
  main.querySelector=()=>null
  main.querySelectorAll=sel=>sel.startsWith('input')?[...fields].filter(([key])=>key.startsWith('#o-')).map(([,v])=>v):[]
  const state={status:{open:{open:false,conditions:{ask_each_job:true,max_disk_bytes:2222222222}}},
    settings:{link_scope:'local',keep_awake_for_jobs:true,ask_before_peer_update:true,retention_days:7,cache_cap_bytes:2345600000,speed_limit_bytes_per_sec:3000000}}
  const writes=[]
  const ctx=vm.createContext({$,state,keychainCard:()=>'',act:fn=>fn(),toast(){},render(){},
    api:async(method,path,patch)=>{
      writes.push([method,path,JSON.parse(JSON.stringify(patch))])
      return path==='/v1/open'?patch:{...state.settings,...patch}
    }})
  vm.runInContext(esc+app.slice(app.indexOf('function connectionScope('),app.indexOf('let licences = null')),ctx)
  ctx.renderSettings()
  for (const id of ['s-awake','o-ask','s-ask-update']) Object.assign($('#'+id),{type:'checkbox',defaultChecked:true,checked:true})
  $('#o-open').type='checkbox'
  Object.assign($('#s-cache'),{value:'2',defaultValue:'2'})
  Object.assign($('#s-speed'),{value:'3',defaultValue:'3'})
  Object.assign($('#s-keep'),{value:'7',defaultValue:'7'})
  Object.assign($('#o-disk'),{value:'2',defaultValue:'2'})
  await $('#save-open').onclick()
  await $('#save-more').onclick()
  assert.deepEqual(writes,[])
  $('#s-keep').value='14'
  $('#s-ask-update').checked=false
  $('#s-ask-update').onchange()
  await $('#save-more').onclick()
  assert.deepEqual(writes,[['PUT','/v1/settings',{retention_days:14}]])
  assert.equal(state.settings.ask_before_peer_update,true)
  assert.equal(state.settings.cache_cap_bytes,2345600000)
  $('#s-awake').checked=false
  await $('#save-open').onclick()
  assert.deepEqual(writes[1],['PUT','/v1/settings',{keep_awake_for_jobs:false}])
  await $('#save-update-policy').onclick()
  assert.deepEqual(writes[2],['PUT','/v1/settings',{ask_before_peer_update:false}])
  $('#o-open').checked=true
  await $('#save-open').onclick()
  assert.equal(writes[3][1],'/v1/open')
  assert.equal(writes[3][2].conditions.max_disk_bytes,2222222222)
  assert.equal(writes[3][2].conditions.ask_each_job,true)
  assert.equal(writes.length,4)
})
