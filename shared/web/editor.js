/* Editor marks, review, alignment and exports. Pure helpers are usable in Node. */
(function(root,factory){
  const api=factory(root);
  if(typeof module!=='undefined'&&module.exports)module.exports=api;
  if(root)root.CzzEditor=api;
  if(typeof document!=='undefined'){
    const boot=()=>{try{api.mount();}catch(error){if(root.console)root.console.error(error);}};
    if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',boot,{once:true});
    else boot();
  }
})(typeof window!=='undefined'?window:globalThis,function(root){
  'use strict';

  const MARK_LABELS={point:'점',open:'끝 미정',range:'구간'};
  const OBSERVED_LABELS={unknown:'미확인',chat:'채팅만',av:'영상·음성'};
  const REVIEW_LABELS={pending:'미검토',accepted:'채택',held:'보류',excluded:'제외'};
  const RELEASE_LABELS={unchecked:'확인 전',waiting:'공개 대기',cleared:'게시 가능',blocked:'게시 제외'};
  const SOURCE_LABELS={manual:'내 표시',rule:'자동 탐지',viewer_comment:'시청자 추천',ai:'AI 추천',chat:'채팅',live_rule:'LIVE 자동'};
  const LIVE_ACTIVE=new Set(['starting','collecting','reconnecting']);
  const LIVE_TERMINAL=new Set(['stopped','ended','error','incomplete','finished','closed']);

  function parseTimecode(value){
    if(typeof value!=='string')return null;
    const match=/^(\d+):([0-5]\d):([0-5]\d)(?:\.(\d{1,3}))?$/.exec(value.trim());
    if(!match)return null;
    const hours=Number(match[1]),minutes=Number(match[2]),seconds=Number(match[3]);
    const milliseconds=Number((match[4]||'').padEnd(3,'0')||0);
    return ((hours*60+minutes)*60+seconds)*1000+milliseconds;
  }

  function formatTimecode(ms){
    const value=Number(ms);
    if(!Number.isFinite(value)||value<0)return '';
    const whole=Math.floor(value),hours=Math.floor(whole/3600000);
    const minutes=Math.floor(whole/60000)%60,seconds=Math.floor(whole/1000)%60;
    const milliseconds=whole%1000;
    return String(hours).padStart(2,'0')+':'+String(minutes).padStart(2,'0')+':'+
      String(seconds).padStart(2,'0')+'.'+String(milliseconds).padStart(3,'0');
  }

  function blockedKeyTarget(target){
    let current=target;
    while(current){
      const tag=String(current.tagName||current.nodeName||'').toLowerCase();
      if(['input','textarea','select','video','dialog'].includes(tag))return true;
      if(current.isContentEditable)return true;
      if(typeof current.getAttribute==='function'){
        const editable=current.getAttribute('contenteditable');
        if(editable!==null&&editable!==undefined&&editable!=='false')return true;
      }
      current=current.parentNode||current.parentElement;
    }
    return false;
  }

  function shouldHandleMarkKey(ev,state){
    state=state||{};ev=ev||{};
    if(ev.code!=='KeyM'||ev.ctrlKey||ev.metaKey||ev.altKey||ev.shiftKey)return false;
    if(ev.repeat||ev.isComposing||ev.defaultPrevented)return false;
    if(state.visible===false||state.active===false||state.activeTab===false||
      state.tabVisible===false||state.hidden===true||state.documentHidden===true)return false;
    if(root.document&&root.document.hidden)return false;
    if(blockedKeyTarget(ev.target||state.eventTarget))return false;
    let pinned;
    if(Object.prototype.hasOwnProperty.call(state,'targetPinned')){
      pinned=state.targetPinned?(state.pinnedTarget||state.selectedTarget||state.target||true):false;
    }else pinned=state.pinnedTarget||state.selectedTarget||state.target||state.pinned||null;
    if(!pinned)return false;
    // E08: point marks remain allowed while an open range exists in the session.
    return true;
  }

  function finiteMs(value){
    if(typeof value==='number'&&Number.isFinite(value))return Math.floor(value);
    if(typeof value==='string'&&value.trim()!==''){
      const parsed=parseTimecode(value);
      if(parsed!==null)return parsed;
      const number=Number(value);
      if(Number.isFinite(number))return Math.floor(number);
    }
    return null;
  }

  function targetIsLive(target){
    const explicit=String(target?.kind||target?.scope||target?.type||'').toLowerCase();
    if(explicit==='live')return true;
    if(explicit==='vod')return false;
    return Boolean(target?.live_sid&&!target?.vod_sid);
  }

  function pickResult(fields,meta){
    const result=Object.assign({},fields);
    for(const [name,value] of Object.entries(meta||{})){
      Object.defineProperty(result,name,{value,enumerable:false,configurable:true});
    }
    Object.defineProperty(result,'pick',{value:result,enumerable:false});
    return result;
  }

  function resolvePick(target,playerState,mode,inputMs,backMs){
    target=target||{};playerState=playerState||{};
    const state=String(target.state||target.status||'').toLowerCase();
    const isLive=targetIsLive(target);
    const active=LIVE_ACTIVE.has(state);
    const terminal=LIVE_TERMINAL.has(state);
    const requested=String(mode||(isLive?'live_now':'player')).toLowerCase();
    const rawBack=Number(backMs)===10000?10000:0;
    const typedMs=finiteMs(inputMs);
    const typed=(error)=>pickResult({mode:'typed',position_ms:typedMs,back_ms:0},{
      ok:typedMs!==null&&!error,allowed:typedMs!==null&&!error,disabled:typedMs===null&&!!error,
      error:error||(typedMs===null?'유효한 시각(HH:MM:SS.mmm)을 입력해 주세요.':undefined),
      requiresTyped:!!error,playerAllowed:error?false:undefined,
    });
    if(requested==='typed')return typed();
    if(requested==='source'){
      const ref=target.ref||null;
      const field=target.field||null;
      const payload=ref?{mode:'source',ref:publicCopy(ref),field:field||'start',back_ms:0}:{mode:'source',source:target.source||target.sid||null,back_ms:0};
      return pickResult(payload,{ok:true,allowed:true,disabled:false});
    }
    if(isLive){
      if(requested==='live_now'||requested==='now'||requested==='10s'||requested==='10초 전'){
        const back=(requested==='10s'||requested==='10초 전')?10000:rawBack;
        if(terminal||!active)return pickResult({mode:'live_now',back_ms:back},{
          ok:false,allowed:false,disabled:true,
          error:'종료된 LIVE에서는 지금 표시를 사용할 수 없습니다. 직접 입력을 이용해 주세요.',
        });
        return pickResult({mode:'live_now',pressed_at_ms:Date.now(),back_ms:back},{ok:true,allowed:true,disabled:false});
      }
      return typed('직접 입력으로 시각을 지정해 주세요.');
    }
    if(requested==='player'||requested==='now'||requested==='10s'||requested==='10초 전'){
      const back=(requested==='10s'||requested==='10초 전')?10000:rawBack;
      const sessionId=playerState.sessionId!==undefined?playerState.sessionId:playerState.session_id;
      const media=playerState.video||playerState.media||{};
      const rawTime=playerState.currentTime!==undefined?playerState.currentTime:media.currentTime;
      const currentTime=Number(rawTime);
      const valid=playerState.ready===true&&playerState.seeking!==true&&sessionId===target.sid&&
        rawTime!==null&&rawTime!==undefined&&Number.isFinite(currentTime)&&currentTime>=0;
      if(valid)return pickResult({mode:'player',position_ms:Math.floor(currentTime*1000),back_ms:back},{ok:true,allowed:true,disabled:false,playerAllowed:true});
      return typed('이 영상의 재생 위치가 필요합니다');
    }
    return typed();
  }

  function msField(object,names){
    if(!object||typeof object!=='object')return null;
    for(const name of names){const value=finiteMs(object[name]);if(value!==null)return value;}
    return null;
  }

  function rangeParts(value){
    if(Array.isArray(value))return {start:finiteMs(value[0]),end:finiteMs(value[1]),shape:value.length>1?'range':'point'};
    if(typeof value==='number')return {start:finiteMs(value),end:null,shape:'point'};
    const object=value||{};
    return {
      start:msField(object,['in_ms','start_ms','anchor_ms','time_ms','position_ms','clip_start_ms']),
      end:msField(object,['out_ms','end_ms','to_ms','clip_end_ms']),
      shape:object.shape||null,
    };
  }

  function overlaps(rangeA,mark){
    const range=rangeParts(rangeA),point=rangeParts(mark);
    const a=range.start===null?0:range.start,b=range.end===null?Infinity:range.end;
    const isRange=point.shape==='range'||(point.end!==null&&point.start!==null&&point.end!==point.start);
    if(!isRange){
      const t=point.start;
      return t!==null&&a<=t&&t<b;
    }
    const s=point.start===null?0:point.start,e=point.end===null?Infinity:point.end;
    return s<b&&a<e;
  }

  function expandRange(refs,durationMs){
    if(!Array.isArray(refs))return null;
    let minimum=null,maximum=null,maximumIsPoint=false;
    for(const ref of refs){
      if(!ref||typeof ref!=='object')continue;
      const aligned=finiteMs(ref.aligned_ms);
      let start,end,point=false;
      if(aligned!==null){start=aligned;end=aligned;point=true;}
      else{
        start=msField(ref,['clip_start_ms','start_ms','anchor_ms','time_ms','position_ms','in_ms']);
        end=msField(ref,['clip_end_ms','end_ms','out_ms','to_ms']);
        if(start===null&&end===null)continue;
        if(start===null)start=end;
        if(end===null){end=start;point=true;}
      }
      if(start===null||end===null)continue;
      minimum=minimum===null?start:Math.min(minimum,start);
      if(maximum===null||end>maximum){maximum=end;maximumIsPoint=point;}
      else if(end===maximum&&point)maximumIsPoint=true;
    }
    if(minimum===null||maximum===null)return null;
    const duration=finiteMs(durationMs);
    let start=Math.max(0,minimum),end=maximum+(maximumIsPoint?1:0);
    if(duration!==null&&duration>=0){start=Math.min(duration,start);end=Math.min(duration,end);}
    if(end<start)end=start;
    const result={in_ms:start,out_ms:end};
    Object.defineProperties(result,{
      start_ms:{value:start,enumerable:false},end_ms:{value:end,enumerable:false},
      range:{value:[start,end],enumerable:false},
    });
    return result;
  }

  function makeOpId(){
    if(root.crypto&&typeof root.crypto.randomUUID==='function')return root.crypto.randomUUID().replaceAll('-','');
    if(root.crypto&&typeof root.crypto.getRandomValues==='function'){
      const bytes=new Uint8Array(16);root.crypto.getRandomValues(bytes);
      return Array.from(bytes,b=>b.toString(16).padStart(2,'0')).join('');
    }
    let out='';while(out.length<32)out+=Math.floor(Math.random()*16).toString(16);
    return out.slice(0,32);
  }

  function cleanStored(value,seen){
    if(value===null||typeof value==='string'||typeof value==='number'||typeof value==='boolean')return value;
    if(value===undefined)return undefined;
    if(seen.has(value))return undefined;
    seen.add(value);
    if(Array.isArray(value))return value.map(item=>cleanStored(item,seen)).filter(item=>item!==undefined);
    const result={};
    for(const [name,item] of Object.entries(value)){
      if(/^(key|token|authorization|x-czzedit-key)$/i.test(name))continue;
      const cleaned=cleanStored(item,seen);
      if(cleaned!==undefined)result[name]=cleaned;
    }
    seen.delete(value);
    return result;
  }

  function createQueue(storage,bootId){
    const storageKey='czzedit:editor:'+String(bootId)+':queue';
    let entries=[];
    const listeners=new Set(),chains=new Map();
    function load(){
      try{
        const raw=storage&&typeof storage.getItem==='function'?storage.getItem(storageKey):null;
        const parsed=raw?JSON.parse(raw):[];
        entries=Array.isArray(parsed)?parsed:(Array.isArray(parsed.items)?parsed.items:[]);
        entries=entries.map(entry=>cleanStored(entry,new Set())).filter(entry=>entry&&typeof entry==='object');
      }catch(error){entries=[];}
    }
    function persist(){
      const safe=entries.map(entry=>cleanStored(entry,new Set()));
      try{if(storage&&typeof storage.setItem==='function')storage.setItem(storageKey,JSON.stringify(safe));}catch(error){}
      for(const listener of listeners)listener(safe.length);
    }
    function itemKey(entry){
      const target=entry.target||{};
      const iid=entry.item_id||entry.command?.item_id||entry.op_id||'';
      return String(target.sid||target.id||'')+':'+iid;
    }
    function removeEntry(entry){
      const op=typeof entry==='string'?entry:entry?.op_id||entry?.command?.op_id;
      const targetEntry=entries.find(item=>(item.op_id||item.command?.op_id)===op);
      entries=entries.filter(item=>(item.op_id||item.command?.op_id)!==op);
      if(targetEntry){
        const key=itemKey(targetEntry);
        const stillPending=entries.some(item=>itemKey(item)===key);
        if(!stillPending)chains.delete(key);
      }
      persist();
    }
    function updateEntry(op,patch){
      const index=entries.findIndex(item=>(item.op_id||item.command?.op_id)===op);
      if(index>=0){entries[index]=cleanStored(Object.assign({},entries[index],patch),new Set());persist();}
    }
    function schedule(entry,submit,opts){
      const key=itemKey(entry);
      const previous=chains.get(key)||Promise.resolve();
      const op=entry.op_id||entry.command?.op_id;
      const strict=Boolean(opts&&opts.strict||entry.depends_on);
      const runner=async()=>{
        const current=entries.find(item=>(item.op_id||item.command?.op_id)===op)||entry;
        const result=await submit(current.command||current,current);
        removeEntry(op);
        return result;
      };
      // Strict/dependent commands stay blocked if the preceding command on the
      // same item failed (E08: range end must wait for range start version).
      const next=strict?previous.then(runner):previous.catch(()=>{}).then(runner);
      chains.set(key,next);
      return next.catch(error=>{
        updateEntry(op,{last_error:error?.message||String(error),last_code:error?.code||'NETWORK',last_status:error?.status||0});
        throw error;
      });
    }
    function enqueue(entry,basis,pick,opId,submit,opts){
      let value;
      if(entry&&typeof entry==='object'&&(entry.target||entry.command||entry.op_id||entry.basis||entry.pick))value=Object.assign({},entry);
      else value={target:entry,basis,pick,op_id:opId};
      if(typeof basis==='function'){submit=basis;opts=pick;}
      else if(typeof pick==='function'){submit=pick;opts=opId;}
      if(!value.op_id&&!value.command?.op_id)value.op_id=makeOpId();
      if(value.command&&!value.command.op_id)value.command.op_id=value.op_id;
      value=cleanStored(value,new Set());
      const op=value.op_id||value.command?.op_id;
      const index=entries.findIndex(item=>(item.op_id||item.command?.op_id)===op);
      if(index>=0)entries[index]=value;else entries.push(value);
      persist();
      if(typeof submit==='function')return schedule(value,submit,opts);
      return value;
    }
    function retry(entry,submit,opts){
      if(typeof entry==='function'){submit=entry;entry=null;}
      if(typeof submit!=='function')return Promise.reject(new Error('재시도 전송 함수가 필요합니다.'));
      const op=typeof entry==='string'?entry:entry?.op_id||entry?.command?.op_id;
      const value=entry&&typeof entry==='object'?entry:(op?entries.find(item=>(item.op_id||item.command?.op_id)===op):entries[0]);
      if(!value)return Promise.resolve(null);
      return schedule(value,submit,opts);
    }
    function clear(){entries=[];chains.clear();persist();}
    load();
    return {
      storageKey,
      enqueue,add:enqueue,push:enqueue,retry,confirmRetry:retry,updateEntry,
      flush:async submit=>{
        const pending=entries.slice();const results=[];
        for(const entry of pending)results.push(await retry(entry,submit));
        return results;
      },
      remove:removeEntry,discard:removeEntry,clear,
      pendingCount:()=>entries.length,count:()=>entries.length,hasPending:()=>entries.length>0,
      get pending(){return entries.slice();},get size(){return entries.length;},
      onChange:listener=>{listeners.add(listener);return()=>listeners.delete(listener);},
    };
  }

  function publicCopy(value){
    if(Array.isArray(value))return value.map(publicCopy);
    if(!value||typeof value!=='object')return value;
    const result={};
    for(const [name,item] of Object.entries(value)){
      if(/^(note|content|author_key|provider_key|key|token|authorization|x-czzedit-key)$/i.test(name))continue;
      result[name]=publicCopy(item);
    }
    return result;
  }

  function manualView(mark){
    const body=mark&&mark.body&&typeof mark.body==='object'?mark.body:{};
    const itemId=mark.item_id||mark.id||body.item_id||'';
    const anchor=finiteMs(mark.anchor_ms)!==null?finiteMs(mark.anchor_ms):finiteMs(body.anchor_ms);
    return {
      id:itemId,item_id:itemId,version:mark.version||body.version||1,source_type:'manual',
      kind:'mark',live_sid:mark.live_sid||null,vod_sid:mark.vod_sid||null,
      anchor_ms:anchor===null?0:anchor,
      end_ms:finiteMs(mark.end_ms)!==null?finiteMs(mark.end_ms):finiteMs(body.end_ms),
      shape:mark.shape||body.shape||'point',
      basis:mark.basis||body.basis||'',
      clamped:Boolean(mark.clamped??body.clamped),
      observed:mark.observed!==undefined?mark.observed:(body.observed||'unknown'),
      pick:mark.pick||body.pick||null,
      end_pick:mark.end_pick||body.end_pick||null,
      capture_reason:mark.capture_reason||body.capture_reason||'',
      collect_reason:mark.collect_reason||body.collect_reason||mark.capture_reason||body.capture_reason||'',
      title:mark.title||('내 표시 '+(MARK_LABELS[mark.shape||body.shape||'point']||'')),
      body:Object.assign({},body),
    };
  }

  function mergeSources(timelineItems,manualMarks,filter){
    const timeline=Array.isArray(timelineItems)?timelineItems:[];
    const manual=Array.isArray(manualMarks)?manualMarks:[];
    const rows=timeline.map(item=>Object.assign({},item)).concat(manual.map(item=>{
      const view=manualView(item);
      delete view.body;
      return view;
    }));
    const wanted=String(filter||'all');
    const selected=rows.filter(item=>{
      if(wanted==='all'||wanted==='전체')return true;
      if(['mine','manual','내 표시'].includes(wanted))return item.source_type==='manual';
      return item.source_type===wanted;
    });
    selected.sort((a,b)=>{
      const anchor=(finiteMs(a.anchor_ms)||0)-(finiteMs(b.anchor_ms)||0);
      if(anchor)return anchor;
      const source=String(a.source_type||'').localeCompare(String(b.source_type||''));
      if(source)return source;
      return String(a.id||a.item_id||'').localeCompare(String(b.id||b.item_id||''));
    });
    return selected;
  }

  function aiPayload(items){
    return (Array.isArray(items)?items:[]).filter(item=>item&&(item.source_type==='rule'||item.source_type==='viewer_comment')).map(item=>publicCopy(item));
  }

  function currentToken(options){
    if(options&&(options.token||options.key))return options.token||options.key;
    if(typeof key!=='undefined')return key;
    return root.key||'';
  }

  async function editorApi(path,body,options){
    options=options||{};
    const endpoint=String(path).startsWith('/api/')?String(path):'/api/'+String(path).replace(/^\/+/,'');
    const headers=Object.assign({'Content-Type':'application/json'},options.headers||{});
    const token=currentToken(options);if(token)headers['X-CzzEdit-Key']=token;
    let signal=options.signal,timer=null;
    if(!signal&&root.AbortSignal&&typeof root.AbortSignal.timeout==='function')signal=root.AbortSignal.timeout(5000);
    else if(!signal&&typeof AbortController!=='undefined'){
      const controller=new AbortController();signal=controller.signal;timer=setTimeout(()=>controller.abort(),5000);
    }
    let response;
    try{
      const fetcher=options.fetch||root.fetch;
      response=await fetcher(endpoint,{method:body===undefined?'GET':'POST',headers,body:body===undefined?undefined:JSON.stringify(body),signal});
    }catch(error){
      const failure=new Error('로컬 편집 서버에 연결하지 못했습니다. 같은 요청으로 다시 시도해 주세요.');
      failure.status=0;failure.code='NETWORK';throw failure;
    }finally{if(timer)clearTimeout(timer);}
    let result={};
    try{result=await response.json();}catch(error){
      if(response.ok){
        const failure=new Error('저장 응답을 읽지 못했습니다. 같은 요청으로 다시 시도해 주세요.');
        failure.status=0;failure.code='NETWORK';throw failure;
      }
    }
    if(!response.ok){
      const failure=new Error(result.error||result.message||'편집 요청을 완료하지 못했습니다.');
      failure.status=response.status;failure.code=result.code||'INPUT';failure.result=result;throw failure;
    }
    return result;
  }

  function latestByItem(rows){
    const latest=new Map();
    for(const row of Array.isArray(rows)?rows:[]){
      if(!row||!row.item_id)continue;
      const old=latest.get(row.item_id);
      if(!old||(row.version||0)>(old.version||0)||((row.version||0)===(old.version||0)&&(row.seq||0)>(old.seq||0))){
        latest.set(row.item_id,row);
      }
    }
    return latest;
  }

  function refKeyString(ref){
    if(!ref||typeof ref!=='object')return '';
    if(ref.type==='manual')return `manual:${ref.item_id}@v${ref.version}`;
    if(ref.type==='chat')return `chat:${ref.scope}:${ref.sid}:${ref.event_id}`;
    if(ref.type==='live_rule')return `live_rule:${ref.sid}:${ref.candidate_id}@r${ref.revision}`;
    return `${ref.type}:${ref.timeline_id}:${ref.item_id}`;
  }

  let controller=null;

  function mount(){
    if(controller)return controller;
    if(typeof document==='undefined'||!document.body)return null;
    const host=document.querySelector('main')||document.body;
    const el=(tag,text,className)=>{
      const node=document.createElement(tag);
      if(text!==undefined&&text!==null)node.textContent=String(text);
      if(className)node.className=className;
      return node;
    };
    const btn=(label,fn,className)=>{
      const node=el('button',label,className||'secondary');
      node.type='button';
      node.onclick=()=>Promise.resolve().then(fn).catch(error=>{setStatus(error?.message||String(error),'bad');});
      return node;
    };
    function makeField(label,kind='text',options){
      const wrap=el('label',label);
      let input;
      if(kind==='select'){
        input=el('select');
        for(const [value,text] of options||[]){
          const option=el('option',text);option.value=value;input.append(option);
        }
      }else if(kind==='textarea'){
        input=el('textarea');input.rows=2;
      }else if(kind==='checkbox'){
        input=el('input');input.type='checkbox';
        wrap.replaceChildren(input,document.createTextNode(' '+label));
        return {wrap,input};
      }else{
        input=el('input');input.type=kind;
      }
      input.setAttribute('aria-label',label);
      wrap.append(input);
      return {wrap,input};
    }

    // State
    const targets=new Map();
    const vodTargets=()=>[...targets.values()].filter(t=>t.kind==='vod');
    let pinnedTarget=null;
    let playerState={sessionId:null,ready:false,seeking:false,currentTime:0,durationMs:null,video:null};
    let timelineMeta=null;
    let timelineItems=[];
    let allMarksMap=new Map(); // item_id -> latest row (including deleted for stale-ref check)
    let marks=[];              // latest non-deleted mark views
    let cuts=[];               // latest non-deleted cut views
    let openRangeItem=null;    // {item_id, version, anchor_ms, basis, pendingStartOpId, pendingEnd}
    let selectedRefMap=new Map(); // refKey -> {ref, meta}
    let editingMark=null;      // mark item being edited (note/time)
    let activeCut=null;        // cut item currently loaded in cut editor (or null for new)
    let cutDirty=false;
    let conflictState=null;    // {kind:'cut'|'mark', item_id, draft, latest}
    let lastPreview=null;
    let lastPreviewOpId=null;
    let previewGeneration=0;
    let exportGeneration=0;
    let cutEditorEpoch=0;
    let pendingCutOp=null;     // {op_id, item_id, base_version, live_sid, vod_sid, signature}
    let externalRefMeta=new Map(); // manual item_id -> {live_sid, vod_sid, version, deleted}
    const DEFINITIVE_ERRORS=new Set(['INPUT','TIME_RANGE','BASIS','SOURCE','REVIEW','VERSION','OP_REUSED','OPEN_RANGE','ORDER','EXPORT_STALE','NOT_FOUND']);
    let activeTab='capture';
    let lastSavedFeedback=null;
    let lastCopiedCutMeta=null;
    let refreshing=false;
    let refreshAgain=false;
    let refreshGeneration=0;
    let queue;
    try{queue=createQueue(root.sessionStorage,typeof bootId!=='undefined'?bootId:'local');}
    catch(error){queue=createQueue(null,'local');}

    // DOM Shell
    const section=el('section','','card');section.id='editor-panel';
    const header=el('div','','ed-header');
    const titleWrap=el('div','','ed-inline');
    titleWrap.append(el('h2','편집 표시 · 컷 검토'));
    const pendingBadge=el('span','','ed-pill warn');pendingBadge.hidden=true;
    const markCountBadge=el('span','내 표시 0','ed-pill');
    const cutCountBadge=el('span','컷 0','ed-pill');
    titleWrap.append(markCountBadge,cutCountBadge,pendingBadge);
    header.append(titleWrap);
    section.append(header);

    const status=el('p','기록 대상을 선택해 주세요.','ed-status');
    status.id='editor-status';status.setAttribute('role','status');status.setAttribute('aria-live','polite');
    function setStatus(text,tone=''){
      status.textContent=text;
      status.className='ed-status'+(tone?' '+tone:'');
    }

    // A. Always-visible Capture Bar
    const captureBar=el('div','','ed-capture');
    const targetField=makeField('기록 대상','select',[['','기록 대상 선택']]);
    const targetSelect=targetField.input;targetSelect.id='editor-target';
    const basisPill=el('span','대상 미선택','ed-pill');basisPill.id='editor-basis-pill';
    const statePill=el('span','','ed-pill');statePill.hidden=true;
    const gapPill=el('span','채팅 공백 가능','ed-pill warn');gapPill.hidden=true;
    const clockText=el('strong','--:--:--');clockText.id='editor-clock';
    const row1=el('div','','ed-row');
    row1.append(targetField.wrap,clockText,basisPill,statePill,gapPill);

    const observedField=makeField('확인 자료','select',[['unknown','미확인'],['chat','채팅만'],['av','영상·음성']]);
    const observedSelect=observedField.input;
    const timeInputField=makeField('시각 직접 입력','text');
    const timeInput=timeInputField.input;timeInput.id='editor-time-input';timeInput.placeholder='00:00:00.000';timeInput.size=13;
    timeInput.oninput=()=>updateCaptureHeader();
    const nowBtn=btn('지금 표시 M',()=>captureNow(0),'');nowBtn.id='editor-now-btn';
    const backBtn=btn('10초 전',()=>captureNow(10000),'secondary');backBtn.id='editor-back-btn';
    const rangeBtn=btn('구간 시작',()=>captureRangeToggle(),'secondary');rangeBtn.id='editor-range-btn';
    const toPointBtn=btn('점으로 전환',()=>convertOpenToPoint(),'secondary');toPointBtn.hidden=true;
    const typedBtn=btn('입력 시각 표시',()=>captureTyped(),'secondary');typedBtn.id='editor-typed-btn';
    const row2=el('div','','ed-row');
    row2.append(nowBtn,backBtn,rangeBtn,toPointBtn,timeInputField.wrap,typedBtn,observedField.wrap);

    const quickHint=el('p','','ed-small');quickHint.id='editor-player-hint';
    const feedbackBar=el('div','','ed-recent-row');feedbackBar.hidden=true;
    const recentWrap=el('div','','ed-recent');recentWrap.id='editor-recent';
    const queueBox=el('div','','ed-queue');queueBox.id='editor-queue';queueBox.hidden=true;

    captureBar.append(row1,row2,quickHint,status,feedbackBar,recentWrap,queueBox);
    section.append(captureBar);

    // Inline Mark Edit Drawer (opened by [메모] / [시각 수정])
    const markEditBox=el('div','','ed-box');markEditBox.hidden=true;markEditBox.style.marginTop='10px';
    const markEditTitle=el('strong','표시 수정');
    const markEditTime=makeField('표시 시각 (HH:MM:SS.mmm)','text');
    const markEditEnd=makeField('구간 끝 (선택)','text');
    const markEditObs=makeField('확인 자료','select',[['unknown','미확인'],['chat','채팅만'],['av','영상·음성']]);
    const markEditNote=makeField('내 메모 (로컬 전용 · 편집표 제외)','textarea');
    const markEditActions=el('div','','ed-row');
    markEditActions.append(
      btn('표시 수정 저장',()=>saveEditingMark(),''),
      btn('점으로 전환',()=>saveEditingMark({shape:'point'}),'secondary'),
      btn('닫기',()=>{editingMark=null;markEditBox.hidden=true;},'secondary')
    );
    markEditBox.append(markEditTitle,markEditTime.wrap,markEditEnd.wrap,markEditObs.wrap,markEditNote.wrap,markEditActions);
    section.append(markEditBox);

    // Mode Tabs
    const tabBar=el('div','','ed-tabbar');tabBar.setAttribute('role','tablist');
    const tabButtons={};
    for(const [id,label] of [['capture','수집 · 최근 표시'],['review','검토 · 근거 · 연결'],['export','전달 · 편집표 / Premiere / Final Cut Pro']]){
      const tb=btn(label,()=>switchTab(id),'secondary');
      tb.setAttribute('role','tab');tb.setAttribute('aria-selected',id===activeTab?'true':'false');
      tabButtons[id]=tb;tabBar.append(tb);
    }
    section.append(tabBar);

    // Panel: Capture summary (all marks list for quick access)
    const panelCapture=el('div','','ed-box');panelCapture.style.marginTop='10px';
    const captureFilterField=makeField('출처 필터','select',[['all','전체'],['mine','내 표시'],['rule','자동 탐지'],['viewer_comment','시청자 추천'],['ai','AI 추천']]);
    const filterSelect=captureFilterField.input;filterSelect.id='editor-filter';filterSelect.onchange=renderSources;
    const captureToolbar=el('div','','ed-row');
    const createTimelineBtn=btn('통합 타임라인 만들기',()=>createVodTimeline(),'secondary');createTimelineBtn.hidden=true;
    const refreshBtn=btn('새로고침',()=>refreshTarget(true),'secondary');
    captureToolbar.append(captureFilterField.wrap,createTimelineBtn,refreshBtn);
    const sourceList=el('div','','ed-list');sourceList.id='editor-source-list';
    panelCapture.append(captureToolbar,sourceList);
    section.append(panelCapture);

    // Panel: Review / Multi-ref / Alignment / Cut Editor
    const panelReview=el('div','','ed-split');panelReview.hidden=true;
    const cutListBox=el('div','','ed-box');
    const cutListHeader=el('div','','ed-row');
    cutListHeader.append(el('strong','저장된 컷 목록'),btn('선택 근거로 새 컷',()=>openNewCutFromSelected(),''));
    const cutListEl=el('div','','ed-list');cutListEl.id='editor-cut-list';
    cutListBox.append(cutListHeader,cutListEl);

    const cutEditorBox=el('div','','ed-box');cutEditorBox.id='editor-cut-editor';
    const cutTitle=el('strong','새 컷 작성');
    const cutMetaBanner=el('div','','ed-pills');
    const previewRangeBanner=el('p','','ed-status ok');previewRangeBanner.hidden=true;

    // Refs section
    const refsHeader=el('div','','ed-row');refsHeader.append(el('strong','선택한 근거 (1~16개)'));
    const refsEl=el('div','','ed-list');refsEl.id='editor-cut-refs';

    // VOD link for LIVE-only cuts
    const vodLinkField=makeField('연결할 다시보기 (LIVE 컷 전용)','select',[['','연결 안 함']]);
    const vodLinkSelect=vodLinkField.input;vodLinkSelect.id='editor-cut-vod';
    vodLinkSelect.onchange=()=>{cutDirty=true;renderCutRefs();};

    // IN/OUT + preview tools
    const cutInField=makeField('IN (HH:MM:SS.mmm)','text');const cutIn=cutInField.input;cutIn.id='editor-cut-in';cutIn.placeholder='비워 두면 미정';
    const cutOutField=makeField('OUT (HH:MM:SS.mmm)','text');const cutOut=cutOutField.input;cutOut.id='editor-cut-out';cutOut.placeholder='비워 두면 미정';
    for(const inp of [cutIn,cutOut])inp.oninput=()=>{cutDirty=true;};
    const inOutActions=el('div','','ed-row');
    inOutActions.append(
      btn('현재 위치 → IN',()=>setBoundaryFromPlayer(cutIn),'secondary'),
      btn('현재 위치 → OUT',()=>setBoundaryFromPlayer(cutOut),'secondary'),
      btn('표시까지 넓혀 보기',()=>expandPreviewOnly(),'secondary'),
      btn('IN 구간 재생',()=>seekCutPreview(),'secondary')
    );

    const viewedField=makeField('원본 영상·음성 재생 확인','checkbox');const viewedInput=viewedField.input;viewedInput.onchange=()=>{cutDirty=true;};
    const reviewField=makeField('검토 상태','select',[['pending','미검토'],['accepted','채택'],['held','보류'],['excluded','제외']]);const reviewSelect=reviewField.input;reviewSelect.id='editor-cut-review';reviewSelect.onchange=()=>{cutDirty=true;};
    const releaseField=makeField('게시 확인','select',[['unchecked','확인 전'],['waiting','공개 대기'],['cleared','게시 가능']]);const releaseSelect=releaseField.input;releaseSelect.id='editor-cut-release';releaseSelect.onchange=()=>{cutDirty=true;};
    const releaseBadge=el('span','','ed-pill');releaseBadge.id='editor-cut-release-badge';

    // 18-column metadata grid
    const metaGrid=el('div','','ed-grid');
    const groupField=makeField('묶음','text');const orderField=makeField('순서 (1~9999)','number');orderField.input.min='1';orderField.input.max='9999';
    const purposeField=makeField('용도','text');const dateField=makeField('방송일 (YYYY-MM-DD)','text');dateField.input.placeholder='2026-01-03';
    const povField=makeField('시점','text');const topicField=makeField('인물·소재','text');
    const roleField=makeField('역할','text');const relatedField=makeField('연관 묶음','text');
    const originUrlField=makeField('공개 원본 URL (HTTPS)','url');const resultUrlField=makeField('결과물 URL (HTTPS)','url');
    for(const f of [groupField,orderField,purposeField,dateField,povField,topicField,roleField,relatedField,originUrlField,resultUrlField]){
      f.input.oninput=()=>{cutDirty=true;};metaGrid.append(f.wrap);
    }

    const memoWrap=el('div','','ed-memos');
    const localMemoWrap=el('div','','ed-memo-local');
    const privateField=makeField('내 메모 (로컬 전용 · 편집표 제외)','textarea');privateField.input.oninput=()=>{cutDirty=true;};
    localMemoWrap.append(privateField.wrap);
    const shareMemoWrap=el('div','','ed-memo-share');
    const shareField=makeField('전달 메모 (편집표 포함)','textarea');shareField.input.oninput=()=>{cutDirty=true;};
    shareMemoWrap.append(shareField.wrap);
    memoWrap.append(localMemoWrap,shareMemoWrap);

    const cutActions=el('div','','ed-row');
    const cutSaveBtn=btn('컷 저장',()=>saveCut({}),'');
    const copyMetaBtn=btn('이전 컷 정보 복사',()=>copyLastCutMeta(),'secondary');
    const blockBtn=btn('게시 제외',()=>blockCurrentCut(),'danger');
    const unblockBtn=btn('게시 제외 해제',()=>unblockCurrentCut(),'secondary');unblockBtn.hidden=true;
    const cutDeleteBtn=btn('컷 삭제',()=>deleteCurrentCut(),'danger');cutDeleteBtn.hidden=true;
    cutActions.append(cutSaveBtn,copyMetaBtn,blockBtn,unblockBtn,cutDeleteBtn);

    const restoreRow=el('div','','ed-row');restoreRow.hidden=true;
    const restoreVerField=makeField('과거 버전','select',[]);
    restoreRow.append(restoreVerField.wrap,btn('선택 버전 복원',()=>restoreCurrentCut(),'secondary'));

    const conflictBox=el('div','','ed-conflict');conflictBox.hidden=true;

    cutEditorBox.append(
      cutTitle,cutMetaBanner,refsHeader,refsEl,vodLinkField.wrap,
      el('div','','ed-grid'),inOutActions,previewRangeBanner,
      el('div','','ed-row'),metaGrid,memoWrap,cutActions,restoreRow,conflictBox
    );
    const boundaryGrid=cutEditorBox.children[6];boundaryGrid.append(cutInField.wrap,cutOutField.wrap);
    const statusRow=cutEditorBox.children[9];statusRow.append(viewedField.wrap,reviewField.wrap,releaseField.wrap,releaseBadge);

    panelReview.append(cutListBox,cutEditorBox);
    section.append(panelReview);

    // Panel: Export Preview & Approval
    const panelExport=el('div','','ed-box ed-export');panelExport.style.marginTop='10px';panelExport.hidden=true;
    const exportModeField=makeField('내보내기 모드','select',[['edit','편집 전달'],['publish_check','게시 전 점검']]);
    const modeSelect=exportModeField.input;modeSelect.id='editor-export-mode';
    const exportGroupField=makeField('묶음 (비우면 전체)','text');const groupInput=exportGroupField.input;groupInput.id='editor-export-group';
    const exportStatus=el('p','미리보기를 승인하면 편집표가 만들어집니다. 이어서 원본을 연결하면 두 편집기용 XML을 받을 수 있습니다.','ed-small');
    exportStatus.setAttribute('role','status');
    const exportSummary=el('div','','ed-pills');
    const blockedWrap=el('div','','ed-list');
    const tableWrap=el('div','','ed-table-wrap');
    const exportLinks=el('div','','links');
    const nlePanel=el('div','','ed-nle');nlePanel.hidden=true;
    const nleLinks=el('div','','links');
    function clearNleLinks(){
      for(const a of nleLinks.querySelectorAll('a'))URL.revokeObjectURL(a.href);
      nleLinks.replaceChildren();
    }
    const previewButton=btn('미리보기 생성',()=>generatePreview(),'');
    const approveButton=btn('내보내기 승인',()=>approveExport(),'');approveButton.disabled=true;
    function invalidatePreview(){
      previewGeneration++;
      exportGeneration++;
      lastPreview=null;lastPreviewOpId=null;approveButton.disabled=true;
      clearNleLinks();nlePanel.replaceChildren();nlePanel.hidden=true;
      exportSummary.replaceChildren();blockedWrap.replaceChildren();tableWrap.replaceChildren();exportLinks.replaceChildren();
      exportStatus.textContent='조건이 바뀌었습니다. 미리보기를 다시 생성해 주세요.';
    }
    modeSelect.onchange=invalidatePreview;groupInput.oninput=invalidatePreview;
    const exportToolbar=el('div','','ed-row');
    exportToolbar.append(exportModeField.wrap,exportGroupField.wrap,previewButton,approveButton);
    panelExport.append(exportToolbar,
      el('p','편집 전달은 채택한 컷을 모읍니다. 게시 전 점검은 묶음 안의 모든 채택 컷이 게시 가능하고 근거를 확인할 수 있을 때만 포함합니다.','ed-small'),
      exportStatus,exportSummary,blockedWrap,tableWrap,exportLinks,nlePanel);
    section.append(panelExport);

    // Mount right below header for always-available capture bar (design.md)
    const headerEl=host.querySelector('header');
    if(headerEl&&headerEl.nextSibling)host.insertBefore(section,headerEl.nextSibling);
    else host.append(section);

    function switchTab(id){
      activeTab=id;
      for(const [k,tb] of Object.entries(tabButtons))tb.setAttribute('aria-selected',k===id?'true':'false');
      panelCapture.hidden=id!=='capture';
      panelReview.hidden=id!=='review';
      panelExport.hidden=id!=='export';
    }

    function targetKey(target){return (target.kind||target.scope)+':'+target.sid;}

    function readLivePlayerState(){
      const video=root.document?.getElementById?.('vod')||playerState.video||null;
      const currentTime=video&&Number.isFinite(video.currentTime)?video.currentTime:playerState.currentTime;
      const seeking=Boolean((video&&video.seeking)||playerState.seeking);
      const durationMs=video&&Number.isFinite(video.duration)?Math.floor(video.duration*1000):playerState.durationMs;
      return {
        sessionId:playerState.sessionId,
        ready:Boolean(playerState.ready),
        seeking,
        currentTime,
        durationMs,
        video,
      };
    }

    function renderTargets(){
      const selected=pinnedTarget?targetKey(pinnedTarget):'';
      const options=[el('option','기록 대상 선택')];options[0].value='';
      for(const target of targets.values()){
        const kindLabel=target.kind==='live'?'LIVE':'VOD';
        const basisLabel=target.basis==='broadcast_elapsed'?'방송 경과':target.basis==='capture_elapsed'?'수집 경과':'영상 시간';
        const option=el('option',`${kindLabel} · ${target.title} · ${basisLabel}`);
        option.value=targetKey(target);options.push(option);
      }
      targetSelect.replaceChildren(...options);
      targetSelect.value=selected;

      const selectedVod=vodLinkSelect.value;
      const vodOpts=[el('option','연결 안 함')];vodOpts[0].value='';
      for(const t of vodTargets()){
        const opt=el('option',`${t.title} (${t.sid.slice(0,8)})`);opt.value=t.sid;vodOpts.push(opt);
      }
      vodLinkSelect.replaceChildren(...vodOpts);
      if([...vodLinkSelect.options].some(o=>o.value===selectedVod))vodLinkSelect.value=selectedVod;
    }

    function updateCaptureHeader(){
      if(!pinnedTarget){
        clockText.textContent='--:--:--';
        basisPill.textContent='대상 미선택';basisPill.className='ed-pill';
        statePill.hidden=true;gapPill.hidden=true;
        nowBtn.disabled=true;backBtn.disabled=true;rangeBtn.disabled=true;toPointBtn.hidden=true;
        quickHint.textContent='기록 대상을 선택하면 M 키나 버튼으로 즉시 표시할 수 있습니다.';
        createTimelineBtn.hidden=true;
        return;
      }
      const isLive=pinnedTarget.kind==='live';
      createTimelineBtn.hidden=isLive||Boolean(timelineMeta&&timelineMeta.session_id===pinnedTarget.sid);
      if(isLive){
        const basisText=pinnedTarget.basis==='broadcast_elapsed'?'방송 시작 후 · 추정':'수집 시작 후 · 추정';
        basisPill.textContent=basisText;basisPill.className='ed-pill ok';
        const st=String(pinnedTarget.state||'').toLowerCase();
        const active=LIVE_ACTIVE.has(st);
        const stateMap={starting:'연결 준비 중',collecting:'채팅 수신 중',reconnecting:'재연결 중',stopping:'저장 중',stopped:'중단됨',ended:'방송 종료',error:'확인 필요',incomplete:'저장 미확인'};
        statePill.textContent=stateMap[st]||st||'상태 미확인';statePill.hidden=false;
        statePill.className='ed-pill '+(active?'ok':'warn');
        const hasGap=st==='reconnecting'||(Array.isArray(pinnedTarget.gaps)&&pinnedTarget.gaps.length>0);
        gapPill.hidden=!hasGap;
        const origin=finiteMs(pinnedTarget.origin_ms);
        if(active&&origin!==null)clockText.textContent=formatTimecode(Math.max(0,Date.now()-origin)).slice(0,8);
        else if(finiteMs(pinnedTarget.watermark_ms)!==null)clockText.textContent=formatTimecode(pinnedTarget.watermark_ms).slice(0,8);
        else clockText.textContent='--:--:--';
        nowBtn.disabled=!active;backBtn.disabled=!active;rangeBtn.disabled=openRangeItem?false:!active;
        quickHint.textContent=active?'LIVE 위치는 모두 추정입니다. M 키로 즉시 점 표시를 남길 수 있습니다.':'종료된 LIVE에서는 지금 표시가 꺼져 있습니다. 직접 입력이나 채팅 줄을 이용해 주세요.';
      }else{
        basisPill.textContent='영상 재생 시간';basisPill.className='ed-pill ok';
        const st=String(pinnedTarget.state||'').toLowerCase();
        const vodStates={collecting:'채팅 대기',paused:'부분 수집',comments_only:'댓글만',finished:'조회 종료',done:'조회 종료'};
        statePill.textContent=vodStates[st]||st||'VOD';statePill.hidden=false;
        statePill.className='ed-pill '+(st==='finished'||st==='done'?'ok':'warn');
        gapPill.hidden=true;
        const ps=readLivePlayerState();
        const playerOk=ps.ready===true&&ps.seeking!==true&&ps.sessionId===pinnedTarget.sid&&Number.isFinite(ps.currentTime)&&ps.currentTime>=0;
        const hasTyped=parseTimecode(timeInput.value.trim())!==null;
        clockText.textContent=playerOk?formatTimecode(Math.floor(ps.currentTime*1000)).slice(0,8):'--:--:--';
        nowBtn.disabled=!playerOk;backBtn.disabled=!playerOk;
        rangeBtn.disabled=openRangeItem?false:(!playerOk&&!hasTyped);
        quickHint.textContent=playerOk?'준비된 앱 재생기의 실제 위치로 표시합니다.':'이 영상의 재생 위치가 필요합니다. 외부 플레이어 시각은 직접 입력 후 입력 시각 표시 또는 구간 시작을 눌러 주세요.';
      }
      if(openRangeItem){
        rangeBtn.textContent='구간 끝 · '+formatTimecode(openRangeItem.anchor_ms).slice(0,8)+'부터';
        toPointBtn.hidden=false;
      }else{
        rangeBtn.textContent='구간 시작';
        toPointBtn.hidden=true;
      }
    }

    function updateBadges(){
      markCountBadge.textContent='내 표시 '+marks.length;
      cutCountBadge.textContent='컷 '+cuts.length;
      const pc=queue.pendingCount();
      pendingBadge.textContent='미전송/미확인 '+pc+'건';
      pendingBadge.hidden=pc===0;
    }

    function renderQueue(){
      const pending=queue.pending;
      updateBadges();
      queueBox.replaceChildren();
      queueBox.hidden=!pending.length;
      if(!pending.length)return;
      queueBox.append(el('strong','저장 여부 미확인 / 대기 요청 ('+pending.length+'건) — 자동 재전송하지 않습니다.'));
      for(const entry of pending){
        const row=el('div','','ed-recent-row');
        const label=(entry.target?.title||entry.target?.sid||'')+' · '+(entry.label||entry.command?.action||'저장');
        const errText=entry.last_error?' · '+entry.last_error:'';
        row.append(el('span',label+errText));
        const actions=el('div','','ed-inline');
        const op=entry.op_id||entry.command?.op_id;
        actions.append(
          btn('같은 요청 다시 보내기',()=>retryQueueEntry(op),''),
          btn('시각 복사',()=>copyEntryTime(entry),'secondary'),
          btn('폐기',()=>{
            queue.discard(op);
            if(openRangeItem&&openRangeItem.pendingStartOpId===op)openRangeItem=null;
            renderQueue();updateCaptureHeader();
            setStatus('대기 요청을 폐기했습니다.','warn');
          },'danger')
        );
        row.append(actions);queueBox.append(row);
      }
    }

    function renderRecent(){
      recentWrap.replaceChildren();
      const recent=marks.slice(-3).reverse();
      for(const m of recent){
        const row=el('div','','ed-recent-row');
        const rangeTxt=m.shape==='range'&&m.end_ms!==null?` ~ ${formatTimecode(m.end_ms)}`:(m.shape==='open'?' (끝 미정)':'');
        const reasonTxt=m.capture_reason?` · 사유: ${m.capture_reason}`:'';
        row.append(el('span',`${formatTimecode(m.anchor_ms)}${rangeTxt} · ${MARK_LABELS[m.shape]||m.shape} · ${OBSERVED_LABELS[m.observed]||m.observed}${m.clamped?' · 0초 제한':''}${reasonTxt}`));
        const actions=el('div','','ed-inline');
        actions.append(
          btn('메모',()=>openMarkEditor(m,true),'secondary'),
          btn('시각 수정',()=>openMarkEditor(m,false),'secondary'),
          btn('삭제',()=>deleteMark(m),'danger')
        );
        row.append(actions);recentWrap.append(row);
      }
    }

    function showFeedback(mark){
      lastSavedFeedback=mark;
      feedbackBar.hidden=false;
      const clamped=mark.clamped?' (0초 하한 제한)':'';
      const reasonTxt=mark.capture_reason?` · ${mark.capture_reason}`:'';
      feedbackBar.replaceChildren(
        el('span',`✓ ${formatTimecode(mark.anchor_ms)} ${MARK_LABELS[mark.shape]||''} 저장됨${clamped}${reasonTxt}`),
      );
      const actions=el('div','','ed-inline');
      actions.append(
        btn('메모',()=>openMarkEditor(mark,true),'secondary'),
        btn('시각 수정',()=>openMarkEditor(mark,false),'secondary'),
        btn('실행 취소',()=>deleteMark(mark),'secondary')
      );
      feedbackBar.append(actions);
    }

    async function copyEntryTime(entry){
      const pick=entry?.pick||entry?.command?.body?.pick;
      let text='';
      if(pick?.mode==='typed'||pick?.mode==='player')text=formatTimecode(pick.position_ms||0);
      else if(entry?.anchor_ms!==undefined)text=formatTimecode(entry.anchor_ms);
      else if(pick?.pressed_at_ms&&entry?.target?.origin_ms)text=formatTimecode(Math.max(0,pick.pressed_at_ms-entry.target.origin_ms-(pick.back_ms||0)));
      if(text){
        timeInput.value=text;
        try{if(root.navigator?.clipboard)await root.navigator.clipboard.writeText(text);}catch(e){}
        setStatus('시각('+text+')을 복사했습니다.','ok');
      }
    }

    async function submitCommandWithQueue(entry,opts){
      const target=entry.target||pinnedTarget;
      const command=entry.command;
      const op=entry.op_id||command.op_id;
      setStatus('저장 중…','warn');
      try{
        const result=await queue.enqueue(entry,async(cmd)=>editorApi('/api/editor/items',cmd),opts);
        renderQueue();
        if(result&&command.kind==='mark'){
          if(!result.deleted){
            const view=manualView(result);
            showFeedback(view);
            // Update open range tracking ONLY if still on same target and same item
            if(pinnedTarget&&target.sid===pinnedTarget.sid&&target.kind===pinnedTarget.kind){
              if(view.shape==='open')openRangeItem={item_id:view.item_id,version:view.version,anchor_ms:view.anchor_ms,basis:view.basis,pendingStartOpId:null};
              else if(openRangeItem&&openRangeItem.item_id===view.item_id)openRangeItem=null;
            }
          }
          setStatus(result.replayed?'이미 저장된 요청을 확인했습니다.':'저장됨','ok');
        }
        // Keep refresh error separate so a successful write is never reported as failed!
        if(pinnedTarget&&target.sid===pinnedTarget.sid&&target.kind===pinnedTarget.kind){
          refreshTarget(false).catch(()=>setStatus('저장됨 (목록 갱신 대기 중)','warn'));
        }
        updateCaptureHeader();
        return result;
      }catch(error){
        if(error&&DEFINITIVE_ERRORS.has(error.code))queue.remove(op);
        renderQueue();
        if(error.code==='VERSION'){
          setStatus('다른 창에서 먼저 수정했습니다. 내용을 비교해 주세요.','bad');
        }else if(error.code==='EDITOR_BUSY'){
          setStatus('저장소가 잠시 사용 중입니다. 같은 요청으로 다시 시도해 주세요.','warn');
        }else{
          setStatus(`저장 여부를 확인하지 못했습니다 (${error.code||'NETWORK'}): ${error.message}`,'bad');
        }
        throw error;
      }
    }

    async function retryQueueEntry(op){
      const entry=queue.pending.find(item=>(item.op_id||item.command?.op_id)===op);
      if(!entry)return;
      setStatus('같은 요청을 다시 보내는 중…','warn');
      try{
        const result=await queue.retry(op,async cmd=>editorApi('/api/editor/items',cmd));
        renderQueue();
        if(result&&entry.command?.kind==='mark'&&!result.deleted)showFeedback(manualView(result));
        setStatus('재전송 저장됨','ok');
        if(pinnedTarget&&entry.target?.sid===pinnedTarget.sid)refreshTarget(false).catch(()=>{});
      }catch(error){
        if(error&&DEFINITIVE_ERRORS.has(error.code)){
          queue.remove(op);
          if(openRangeItem&&openRangeItem.pendingStartOpId===op)openRangeItem=null;
        }
        renderQueue();updateCaptureHeader();
        setStatus(`재전송 실패 (${error.code||'NETWORK'}): ${error.message}`,'bad');
      }
    }

    function requireTarget(){
      if(!pinnedTarget){setStatus('기록 대상을 먼저 선택해 주세요.','warn');return false;}
      return true;
    }

    function cleanPickPayload(result){
      const copy={mode:result.mode,back_ms:result.back_ms||0};
      if(result.mode==='live_now')copy.pressed_at_ms=result.pressed_at_ms;
      else if(result.mode==='player'||result.mode==='typed')copy.position_ms=result.position_ms;
      else if(result.mode==='source'){copy.ref=publicCopy(result.ref);copy.field=result.field||'start';}
      return copy;
    }

    function createMarkCommand(target,shape,pickResultObj,observed,noteText){
      const itemId=makeOpId(),opId=makeOpId();
      const basis=target.kind==='live'?(target.basis||'capture_elapsed'):'video_playback_ms';
      const body={basis,shape,pick:cleanPickPayload(pickResultObj),end_pick:null,note:noteText||'',observed:observed||'unknown'};
      const command={op_id:opId,item_id:itemId,kind:'mark',action:'create',base_version:0,live_sid:target.kind==='live'?target.sid:null,vod_sid:target.kind==='vod'?target.sid:null,body};
      return {target:publicCopy(target),op_id:opId,item_id:itemId,basis,pick:body.pick,label:MARK_LABELS[shape]||'점',command};
    }

    async function captureNow(backMs){
      if(!requireTarget())return;
      const target=Object.assign({},pinnedTarget);
      const mode=target.kind==='live'?'live_now':'player';
      const picked=resolvePick(target,readLivePlayerState(),mode,null,backMs);
      if(picked.disabled||!picked.ok){setStatus(picked.error||'시각을 확인할 수 없습니다.','warn');return;}
      const entry=createMarkCommand(target,'point',picked,observedSelect.value,'');
      try{await submitCommandWithQueue(entry);}catch(e){}
    }

    async function captureTyped(){
      if(!requireTarget())return;
      const raw=timeInput.value.trim();
      const ms=parseTimecode(raw);
      if(ms===null){setStatus('시각은 H+:MM:SS[.mmm] 형식으로 입력해 주세요.','warn');timeInput.focus();return;}
      const target=Object.assign({},pinnedTarget);
      const picked=resolvePick(target,readLivePlayerState(),'typed',ms,0);
      const entry=createMarkCommand(target,'point',picked,observedSelect.value,'');
      try{await submitCommandWithQueue(entry);}catch(e){}
    }

    async function captureRangeToggle(){
      if(!requireTarget())return;
      const target=Object.assign({},pinnedTarget);
      const rawTyped=timeInput.value.trim();
      let picked;
      if(rawTyped){
        const ms=parseTimecode(rawTyped);
        if(ms===null){setStatus('시각은 H+:MM:SS[.mmm] 형식으로 입력해 주세요.','warn');return;}
        picked=resolvePick(target,readLivePlayerState(),'typed',ms,0);
      }else{
        picked=resolvePick(target,readLivePlayerState(),target.kind==='live'?'live_now':'player',null,0);
      }
      if(picked.disabled||!picked.ok){setStatus(picked.error||'시각을 확인할 수 없습니다.','warn');return;}
      if(!openRangeItem){
        const entry=createMarkCommand(target,'open',picked,observedSelect.value,'');
        const tempAnchor=picked.mode==='typed'||picked.mode==='player'?picked.position_ms:(target.origin_ms?Math.max(0,picked.pressed_at_ms-target.origin_ms):0);
        openRangeItem={item_id:entry.item_id,version:0,anchor_ms:tempAnchor,basis:entry.basis,pendingStartOpId:entry.op_id};
        updateCaptureHeader();
        try{
          const result=await submitCommandWithQueue(entry,{strict:true});
          if(result&&openRangeItem&&openRangeItem.item_id===result.item_id){
            openRangeItem={item_id:result.item_id,version:result.version,anchor_ms:result.body.anchor_ms,basis:result.body.basis,pendingStartOpId:null};
          }
        }catch(e){
          if(e.code&&e.code!=='NETWORK'&&e.code!=='EDITOR_BUSY')openRangeItem=null;
        }
        updateCaptureHeader();
      }else{
        const currentOpen=Object.assign({},openRangeItem);
        const endPick=cleanPickPayload(picked);
        const opId=makeOpId();
        const command={
          op_id:opId,item_id:currentOpen.item_id,kind:'mark',action:'update',
          base_version:currentOpen.version||1,
          live_sid:target.kind==='live'?target.sid:null,
          vod_sid:target.kind==='vod'?target.sid:null,
          body:{shape:'range',end_pick:endPick},
        };
        const entry={target:publicCopy(target),op_id:opId,item_id:currentOpen.item_id,basis:currentOpen.basis,pick:endPick,label:'구간 끝',depends_on:currentOpen.pendingStartOpId||undefined,command};
        setStatus('구간 끝 저장 중…','warn');
        try{
          const result=await queue.enqueue(entry,async(cmd,cur)=>{
            // If range start was still in flight, pick up its committed version first.
            if(cur.depends_on&&openRangeItem&&openRangeItem.item_id===cmd.item_id&&openRangeItem.version>0){
              cmd=Object.assign({},cmd,{base_version:openRangeItem.version});
            }
            return editorApi('/api/editor/items',cmd);
          },{strict:true});
          renderQueue();
          openRangeItem=null;
          showFeedback(manualView(result));
          setStatus('구간을 저장했습니다.','ok');
          refreshTarget(false).catch(()=>{});
        }catch(error){
          if(error&&DEFINITIVE_ERRORS.has(error.code))queue.remove(opId);
          renderQueue();
          if(error.code==='TIME_RANGE')setStatus('끝 시각이 시작보다 빠르거나 같습니다. 끝 시각을 다시 입력하거나 점으로 전환해 주세요.','bad');
          else setStatus(`구간 끝 저장 실패 (${error.code||'NETWORK'}): ${error.message}`,'bad');
        }
        updateCaptureHeader();
      }
    }

    async function convertOpenToPoint(){
      if(!requireTarget()||!openRangeItem)return;
      const target=Object.assign({},pinnedTarget);
      const command={
        op_id:makeOpId(),item_id:openRangeItem.item_id,kind:'mark',action:'update',
        base_version:openRangeItem.version||1,
        live_sid:target.kind==='live'?target.sid:null,
        vod_sid:target.kind==='vod'?target.sid:null,
        body:{shape:'point',end_pick:null},
      };
      try{
        await submitCommandWithQueue({target:publicCopy(target),op_id:command.op_id,item_id:command.item_id,label:'점으로 전환',command},{strict:true});
        openRangeItem=null;updateCaptureHeader();
      }catch(e){}
    }

    function openMarkEditor(mark,focusNote){
      editingMark=mark;
      markEditBox.hidden=false;
      markEditTitle.textContent=`표시 수정 · v${mark.version}`;
      markEditTime.input.value=formatTimecode(mark.anchor_ms);
      markEditEnd.input.value=mark.end_ms!==null&&mark.end_ms!==undefined?formatTimecode(mark.end_ms):'';
      markEditEnd.wrap.hidden=mark.shape!=='range';
      markEditObs.input.value=mark.observed||'unknown';
      markEditNote.input.value=mark.body?.note||'';
      if(focusNote)markEditNote.input.focus();else markEditTime.input.focus();
    }

    async function saveEditingMark(override){
      if(!editingMark)return;
      const target=editingMark.live_sid?{kind:'live',sid:editingMark.live_sid}:{kind:'vod',sid:editingMark.vod_sid};
      const body={observed:markEditObs.input.value,note:markEditNote.input.value};
      if(override&&override.shape==='point'){
        body.shape='point';body.end_pick=null;
      }else{
        const ms=parseTimecode(markEditTime.input.value);
        if(ms===null){setStatus('표시 시각 형식을 확인해 주세요.','warn');return;}
        if(ms!==editingMark.anchor_ms)body.pick={mode:'typed',position_ms:ms,back_ms:0};
        if(editingMark.shape==='range'){
          const endStr=markEditEnd.input.value.trim();
          if(endStr){
            const endMs=parseTimecode(endStr);
            if(endMs===null){setStatus('구간 끝 시각 형식을 확인해 주세요.','warn');return;}
            if(endMs!==editingMark.end_ms)body.end_pick={mode:'typed',position_ms:endMs,back_ms:0};
          }
        }
      }
      const command={
        op_id:makeOpId(),item_id:editingMark.item_id,kind:'mark',action:'update',
        base_version:editingMark.version,
        live_sid:target.kind==='live'?target.sid:null,
        vod_sid:target.kind==='vod'?target.sid:null,
        body,
      };
      try{
        await submitCommandWithQueue({target,op_id:command.op_id,item_id:command.item_id,label:'표시 수정',command});
        editingMark=null;markEditBox.hidden=true;
      }catch(e){}
    }

    async function deleteMark(mark){
      const target=mark.live_sid?{kind:'live',sid:mark.live_sid}:{kind:'vod',sid:mark.vod_sid};
      const command={
        op_id:makeOpId(),item_id:mark.item_id,kind:'mark',action:'delete',
        base_version:mark.version,
        live_sid:target.kind==='live'?target.sid:null,
        vod_sid:target.kind==='vod'?target.sid:null,
        body:{},
      };
      try{
        const res=await submitCommandWithQueue({target,op_id:command.op_id,item_id:command.item_id,label:'표시 삭제',command});
        if(res&&res.deleted){
          feedbackBar.hidden=false;
          feedbackBar.replaceChildren(
            el('span',`${formatTimecode(mark.anchor_ms)} 표시를 삭제했습니다.`),
            btn('삭제 취소(복원)',()=>restoreMarkVersion(mark.item_id,res.version,mark.version,target),'secondary')
          );
        }
      }catch(e){}
    }

    async function restoreMarkVersion(itemId,baseVersion,fromVersion,target){
      const command={
        op_id:makeOpId(),item_id:itemId,kind:'mark',action:'restore',
        base_version:baseVersion,
        live_sid:target.kind==='live'?target.sid:null,
        vod_sid:target.kind==='vod'?target.sid:null,
        body:{from_version:fromVersion},
      };
      try{await submitCommandWithQueue({target,op_id:command.op_id,item_id:itemId,label:'표시 복원',command});}catch(e){}
    }

    async function addManual(source){
      source=source||{};
      let ref=source.ref||null;
      let field=source.field||null;
      if(!ref&&Array.isArray(source.refs)&&source.refs.length===1)ref=source.refs[0];
      if(Array.isArray(ref))ref=ref[0];
      const kind=source.kind||source.scope||(ref?.scope)||(ref?.type==='live_rule'?'live':'vod');
      const sid=source.sid||source.session_id||source.live_sid||source.vod_sid||ref?.sid||pinnedTarget?.sid;
      if(!sid){setStatus('기록 대상을 먼저 선택해 주세요.','warn');return null;}
      const target=targets.get(kind+':'+sid)||{kind,sid,title:source.title||sid,state:source.state||'collecting',basis:kind==='live'?'capture_elapsed':'video_playback_ms'};
      if(!targets.has(kind+':'+sid)){targets.set(kind+':'+sid,target);renderTargets();}
      let picked;
      if(ref&&typeof ref==='object'&&ref.type&&ref.type!=='manual'){
        const cleanRef=publicCopy(ref);
        if(!field){
          if(cleanRef.type==='chat')field='time';
          else if(cleanRef.type==='live_rule'||cleanRef.type==='rule')field=cleanRef.field||'start';
          else field='start';
        }
        picked={mode:'source',ref:cleanRef,field,back_ms:0};
      }else{
        const anchor=finiteMs(source.anchor_ms)!==null?finiteMs(source.anchor_ms):finiteMs(source.time_ms)!==null?finiteMs(source.time_ms):finiteMs(source.peak_ms)||0;
        picked={mode:'typed',position_ms:anchor,back_ms:0};
      }
      const entry=createMarkCommand(target,'point',picked,observedSelect.value,'');
      try{
        const res=await submitCommandWithQueue(entry);
        return res;
      }catch(e){return null;}
    }

    async function fetchAllChanges(scopeName,sid){
      let after=0,through=null;const all=[];
      while(true){
        const qs=`after_seq=${after}&limit=200`+(through!==null?`&through_seq=${through}`:'');
        const res=await editorApi(`/api/editor/${scopeName}/${encodeURIComponent(sid)}?${qs}`);
        if(through===null)through=res.through_seq;
        if(Array.isArray(res.changes))all.push(...res.changes);
        if(!res.more||!res.changes?.length||res.next_seq<=after)break;
        after=res.next_seq;
      }
      return all;
    }

    async function refreshTarget(force){
      if(!pinnedTarget)return;
      if(refreshing){refreshAgain=true;return;}
      refreshing=true;
      const ownTarget=pinnedTarget;
      const ownGen=++refreshGeneration;
      try{
        const changes=await fetchAllChanges(ownTarget.kind==='live'?'live':'vod',ownTarget.sid);
        if(ownGen!==refreshGeneration||!pinnedTarget||pinnedTarget.sid!==ownTarget.sid)return;
        // E16: pick highest version FIRST, then exclude deleted items!
        const latest=latestByItem(changes);
        allMarksMap=new Map();
        const nextMarks=[],nextCuts=[];
        let foundOpen=null;
        for(const row of latest.values()){
          if(row.kind==='mark'){
            allMarksMap.set(row.item_id,row);
            if(!row.deleted){
              const view=manualView(row);
              nextMarks.push(view);
              if(view.shape==='open')foundOpen={item_id:view.item_id,version:view.version,anchor_ms:view.anchor_ms,basis:view.basis,pendingStartOpId:null};
            }
          }else if(row.kind==='cut'&&!row.deleted){
            nextCuts.push(row);
          }
        }
        nextMarks.sort((a,b)=>(a.anchor_ms-b.anchor_ms)||a.item_id.localeCompare(b.item_id));
        nextCuts.sort((a,b)=>{
          const ga=String(a.body?.group||''),gb=String(b.body?.group||'');
          if(ga!==gb)return ga.localeCompare(gb);
          return ((a.body?.order||9999)-(b.body?.order||9999))||a.item_id.localeCompare(b.item_id);
        });
        marks=nextMarks;cuts=nextCuts;
        if(!openRangeItem?.pendingStartOpId)openRangeItem=foundOpen;
        updateBadges();updateCaptureHeader();renderRecent();renderSources();renderCutList();
        if(force)setStatus(`내 표시 ${marks.length}건 · 컷 ${cuts.length}건을 불러왔습니다.`,'ok');
      }catch(error){
        if(force)setStatus(error.message,'bad');
      }finally{
        refreshing=false;
        if(refreshAgain){refreshAgain=false;refreshTarget(false).catch(()=>{});}
      }
    }

    function renderSources(){
      const itemsForTarget=timelineMeta&&pinnedTarget&&timelineMeta.session_id===pinnedTarget.sid?timelineItems:[];
      const rows=mergeSources(itemsForTarget,marks,filterSelect.value);
      sourceList.replaceChildren();
      if(!rows.length){sourceList.append(el('p','표시할 항목이 없습니다.','ed-small'));return;}
      for(const item of rows){
        const card=el('div','','ed-item');
        const top=el('div','','ed-row');
        const rangeTxt=item.source_type==='manual'&&item.shape==='range'&&item.end_ms!==null?` ~ ${formatTimecode(item.end_ms)}`:(item.source_type==='manual'&&item.shape==='open'?' (끝 미정)':'');
        top.append(el('strong',`${formatTimecode(item.anchor_ms)}${rangeTxt}`),el('span',SOURCE_LABELS[item.source_type]||item.source_type,'ed-pill ok'));
        // Overlap badges with rule/comment ranges
        if(item.source_type==='manual'&&itemsForTarget.length){
          const hit=itemsForTarget.filter(t=>overlaps(t,item)).length;
          if(hit>0)top.append(el('span',`겹침 ${hit}`,'ed-pill warn'));
        }
        if(item.source_type==='manual'){
          if(item.clamped)top.append(el('span','0초 제한','ed-pill warn'));
          top.append(el('span',OBSERVED_LABELS[item.observed]||item.observed,'ed-pill'));
        }
        card.append(top);
        card.append(el('span',item.title||item.id||'','ed-small'));
        const itemReason=item.collect_reason||item.capture_reason||item.reason_summary||'';
        if(itemReason)card.append(el('span','수집 사유: '+itemReason,'ed-small'));
        const actions=el('div','','ed-row');
        if(item.source_type==='manual'){
          const fullMark=marks.find(m=>m.item_id===item.item_id)||item;
          const ref={type:'manual',item_id:fullMark.item_id,version:fullMark.version};
          const rk=refKeyString(ref);
          const pickCheck=makeField('근거 선택','checkbox');
          pickCheck.input.checked=selectedRefMap.has(rk);
          pickCheck.input.onchange=()=>{
            if(pickCheck.input.checked)selectedRefMap.set(rk,{ref,meta:fullMark});
            else selectedRefMap.delete(rk);
            if(!activeCut)renderCutRefs();
          };
          actions.append(
            pickCheck.wrap,
            btn('메모',()=>openMarkEditor(fullMark,true),'secondary'),
            btn('시각 수정',()=>openMarkEditor(fullMark,false),'secondary'),
            btn('이 표시로 컷 만들기',()=>{selectedRefMap.clear();selectedRefMap.set(rk,{ref,meta:fullMark});openNewCutFromSelected();},''),
            btn('삭제',()=>deleteMark(fullMark),'danger')
          );
        }else if(timelineMeta&&pinnedTarget){
          const tid=timelineMeta.id,sid=pinnedTarget.sid;
          const ref={type:item.source_type,timeline_id:tid,item_id:item.id};
          if(item.source_type==='rule')ref.field='start';
          const rk=refKeyString(ref);
          const pickCheck=makeField('근거 선택','checkbox');
          pickCheck.input.checked=selectedRefMap.has(rk);
          pickCheck.input.onchange=()=>{
            if(pickCheck.input.checked)selectedRefMap.set(rk,{ref,meta:item});
            else selectedRefMap.delete(rk);
            if(!activeCut)renderCutRefs();
          };
          actions.append(pickCheck.wrap);
          if(item.source_type==='rule'){
            const peakRef={type:'rule',timeline_id:tid,item_id:item.id,field:'peak'};
            const peakBtn=btn('정점 근거 선택',()=>{selectedRefMap.set(rk,{ref:peakRef,meta:Object.assign({},item,{anchor_ms:item.peak_ms??item.anchor_ms})});if(!activeCut)renderCutRefs();setStatus('자동 정점 근거를 선택했습니다(같은 항목의 시작 근거를 대체).','ok');},'secondary');
            actions.append(
              peakBtn,
              btn('시작 표시 추가',()=>addManual({kind:'vod',sid,timeline_id:tid,item_id:item.id,anchor_ms:item.anchor_ms,title:item.title,ref,field:'start'}),'secondary'),
              btn('정점 표시 추가',()=>addManual({kind:'vod',sid,timeline_id:tid,item_id:item.id,anchor_ms:item.peak_ms??item.anchor_ms,title:item.title,ref:peakRef,field:'peak'}),'secondary')
            );
          }else{
            actions.append(btn('내 표시 추가',()=>addManual({kind:'vod',sid,timeline_id:tid,item_id:item.id,anchor_ms:item.anchor_ms,title:item.title,ref,field:'start'}),'secondary'));
          }
        }
        card.append(actions);
        sourceList.append(card);
      }
    }

    function isLiveManualRef(cut,ref){
      if(!ref||typeof ref!=='object')return false;
      if(ref.type==='live_rule'||(ref.type==='chat'&&ref.scope==='live'))return true;
      if(ref.type!=='manual')return false;
      const meta=allMarksMap.get(ref.item_id)||externalRefMeta.get(ref.item_id);
      if(meta)return Boolean(meta.live_sid);
      return Boolean(cut&&cut.live_sid&&pinnedTarget&&pinnedTarget.kind==='vod');
    }

    function cutNeedsAlignment(cut){
      const refs=cut?.body?.refs||[];
      if(!cut?.vod_sid)return refs.some(r=>isLiveManualRef(cut,r));
      return refs.some(r=>isLiveManualRef(cut,r)&&r.aligned_ms==null);
    }

    function renderCutList(){
      cutListEl.replaceChildren();
      if(!cuts.length){cutListEl.append(el('p','저장된 컷이 없습니다. 표시를 선택해 새 컷을 만들어 주세요.','ed-small'));return;}
      for(const cut of cuts){
        const b=cut.body||{};
        const card=el('div','','ed-item'+(activeCut&&activeCut.item_id===cut.item_id?' selected':''));
        const head=el('div','','ed-row');
        const gLabel=(b.group||'묶음 미지정')+(b.order!=null?` #${b.order}`:'');
        head.append(el('strong',gLabel),el('span',REVIEW_LABELS[b.review]||b.review,'ed-pill '+(b.review==='accepted'?'ok':b.review==='held'?'warn':'')),el('span',RELEASE_LABELS[b.release]||b.release,'ed-pill '+(b.release==='cleared'?'ok':b.release==='blocked'?'bad':'')));
        if(cutNeedsAlignment(cut))head.append(el('span','다시보기 위치 미확인','ed-pill warn'));
        const changed=(b.refs||[]).some(r=>r.type==='manual'&&allMarksMap.has(r.item_id)&&(allMarksMap.get(r.item_id).deleted||allMarksMap.get(r.item_id).version>r.version));
        if(changed)head.append(el('span','원본 변경됨','ed-pill bad'));
        card.append(head);
        const span=b.in_ms!=null&&b.out_ms!=null?`${formatTimecode(b.in_ms)} — ${formatTimecode(b.out_ms)}`:'IN/OUT 미정';
        card.append(el('span',`${span} · 근거 ${(b.refs||[]).length}개 · v${cut.version}${b.role?' · '+b.role:''}`,'ed-small'));
        card.append(btn('열기 / 검토',()=>loadCutIntoEditor(cut),'secondary'));
        cutListEl.append(card);
      }
    }

    function currentCutRefsList(){
      if(activeCut)return (activeCut.body?.refs||[]).map(r=>({ref:Object.assign({},r),meta:allMarksMap.get(r.item_id)||null}));
      return [...selectedRefMap.values()];
    }

    function renderCutRefs(){
      refsEl.replaceChildren();
      const entries=currentCutRefsList();
      if(!entries.length){refsEl.append(el('p','아직 선택된 근거가 없습니다. [수집 · 최근 표시] 탭에서 근거를 선택해 주세요.','ed-small'));return;}
      const hasVod=Boolean((activeCut&&activeCut.vod_sid)||vodLinkSelect.value||(pinnedTarget&&pinnedTarget.kind==='vod'));
      for(let i=0;i<entries.length;i++){
        const {ref,meta}=entries[i];
        const row=el('div','','ed-ref-row');
        const label=el('span',refKeyString(ref));
        row.append(label);
        const refReason=meta?.capture_reason||meta?.collect_reason||meta?.reason_summary||ref.collect_reason||'';
        if(refReason)row.append(el('span',refReason,'ed-pill'));
        if(ref.type==='manual'&&allMarksMap.has(ref.item_id)){
          const latest=allMarksMap.get(ref.item_id);
          if(latest.deleted)row.append(el('span','원본 삭제됨','ed-pill bad'));
          else if(latest.version>ref.version)row.append(el('span',`원본 변경됨(v${latest.version})`,'ed-pill warn'));
        }
        const isLiveRef=isLiveManualRef(activeCut,ref);
        if(isLiveRef&&hasVod){
          const alignInput=el('input');alignInput.type='text';alignInput.placeholder='대응 HH:MM:SS.mmm';alignInput.size=14;
          alignInput.value=ref.aligned_ms!=null?formatTimecode(ref.aligned_ms):'';
          alignInput.setAttribute('aria-label','다시보기 대응 시각');
          alignInput.onchange=()=>{
            const raw=alignInput.value.trim();
            const parsed=raw===''?null:parseTimecode(raw);
            if(raw!==''&&parsed===null){setStatus('대응 시각은 HH:MM:SS.mmm 형식이어야 합니다.','warn');return;}
            if(activeCut)activeCut.body.refs[i].aligned_ms=parsed;
            else ref.aligned_ms=parsed;
            cutDirty=true;
          };
          row.append(
            alignInput,
            btn('현재 위치 대응',()=>{
              const ps=readLivePlayerState();
              const targetVod=(activeCut&&activeCut.vod_sid)||vodLinkSelect.value||(pinnedTarget?.kind==='vod'?pinnedTarget.sid:null);
              if(!ps.ready||ps.seeking||ps.sessionId!==targetVod){setStatus('연결된 VOD 재생기의 준비된 위치가 필요합니다.','warn');return;}
              const ms=Math.floor(ps.currentTime*1000);
              alignInput.value=formatTimecode(ms);
              if(activeCut)activeCut.body.refs[i].aligned_ms=ms;else ref.aligned_ms=ms;
              cutDirty=true;
              setStatus('대응 시각을 입력했습니다. 컷 저장을 눌러 확정해 주세요.','ok');
            },'secondary'),
            btn('대응 해제',()=>{
              alignInput.value='';
              if(activeCut)delete activeCut.body.refs[i].aligned_ms;else delete ref.aligned_ms;
              cutDirty=true;
            },'secondary')
          );
        }
        row.append(btn('제거',()=>{
          if(activeCut)activeCut.body.refs.splice(i,1);
          else selectedRefMap.delete(refKeyString(ref));
          cutDirty=true;renderCutRefs();
        },'danger'));
        refsEl.append(row);
      }
    }

    function openNewCutFromSelected(){
      cutEditorEpoch++;
      activeCut=null;pendingCutOp=null;cutDirty=false;conflictBox.hidden=true;previewRangeBanner.hidden=true;
      cutTitle.textContent='새 컷 작성';
      cutMetaBanner.replaceChildren();
      cutIn.value='';cutOut.value='';viewedInput.checked=false;
      reviewSelect.value='pending';releaseSelect.value='unchecked';
      releaseBadge.textContent='확인 전';releaseBadge.className='ed-pill';
      for(const f of [groupField,orderField,purposeField,dateField,povField,topicField,roleField,relatedField,originUrlField,resultUrlField,privateField,shareField])f.input.value='';
      vodLinkSelect.value='';vodLinkSelect.disabled=false;
      vodLinkField.wrap.hidden=!(pinnedTarget&&pinnedTarget.kind==='live');
      blockBtn.hidden=false;unblockBtn.hidden=true;cutDeleteBtn.hidden=true;restoreRow.hidden=true;
      renderCutRefs();switchTab('review');
    }

    function loadCutIntoEditor(cut){
      cutEditorEpoch++;
      activeCut=JSON.parse(JSON.stringify(cut));
      pendingCutOp=null;
      cutDirty=false;conflictBox.hidden=true;previewRangeBanner.hidden=true;
      const unknownManuals=(activeCut.body?.refs||[]).filter(r=>r.type==='manual'&&!allMarksMap.has(r.item_id)&&!externalRefMeta.has(r.item_id));
      if(unknownManuals.length){
        const ownCutId=activeCut.item_id;
        Promise.all(unknownManuals.map(r=>editorApi('/api/editor/items/'+r.item_id).then(res=>{externalRefMeta.set(r.item_id,res);}).catch(()=>{}))).then(()=>{
          if(activeCut&&activeCut.item_id===ownCutId)renderCutRefs();
          renderCutList();
        });
      }
      const b=activeCut.body||{};
      cutTitle.textContent=`컷 검토 · ${activeCut.item_id.slice(0,8)} (v${activeCut.version})`;
      cutMetaBanner.replaceChildren();
      if(activeCut.live_sid)cutMetaBanner.append(el('span','LIVE '+activeCut.live_sid.slice(0,8),'ed-pill'));
      if(activeCut.vod_sid)cutMetaBanner.append(el('span','VOD '+activeCut.vod_sid.slice(0,8),'ed-pill ok'));
      cutIn.value=b.in_ms!=null?formatTimecode(b.in_ms):'';
      cutOut.value=b.out_ms!=null?formatTimecode(b.out_ms):'';
      viewedInput.checked=Boolean(b.viewed);
      reviewSelect.value=b.review||'pending';
      releaseSelect.value=b.release==='blocked'?'unchecked':(b.release||'unchecked');
      releaseSelect.disabled=b.release==='blocked';
      releaseBadge.textContent=RELEASE_LABELS[b.release]||b.release;
      releaseBadge.className='ed-pill '+(b.release==='cleared'?'ok':b.release==='blocked'?'bad':'');
      groupField.input.value=b.group||'';orderField.input.value=b.order!=null?String(b.order):'';
      purposeField.input.value=b.purpose||'';dateField.input.value=b.date||'';
      povField.input.value=b.pov||'';topicField.input.value=b.topic||'';
      roleField.input.value=b.role||'';relatedField.input.value=b.related_group||'';
      originUrlField.input.value=b.origin_url||'';resultUrlField.input.value=b.result_url||'';
      privateField.input.value=b.note||'';shareField.input.value=b.share_note||'';
      vodLinkSelect.value=activeCut.vod_sid||'';
      vodLinkSelect.disabled=Boolean(activeCut.vod_sid);
      vodLinkField.wrap.hidden=!activeCut.live_sid;
      blockBtn.hidden=b.release==='blocked';
      unblockBtn.hidden=b.release!=='blocked';
      cutDeleteBtn.hidden=false;
      // Restore selector for historical versions
      const verOpts=[];
      for(let v=1;v<activeCut.version;v++){const o=el('option','v'+v);o.value=String(v);verOpts.push(o);}
      restoreVerField.input.replaceChildren(...verOpts);
      restoreRow.hidden=!verOpts.length;
      renderCutRefs();renderCutList();switchTab('review');
    }

    function setBoundaryFromPlayer(targetInput){
      const ps=readLivePlayerState();
      const targetVod=(activeCut&&activeCut.vod_sid)||vodLinkSelect.value||(pinnedTarget?.kind==='vod'?pinnedTarget.sid:null);
      if(!ps.ready||ps.seeking||ps.sessionId!==targetVod){setStatus('준비된 같은 VOD의 재생 위치가 필요합니다.','warn');return;}
      targetInput.value=formatTimecode(Math.floor(ps.currentTime*1000));
      cutDirty=true;
    }

    function expandPreviewOnly(){
      const refs=currentCutRefsList().map(entry=>{
        const r=entry.ref,m=entry.meta||{};
        return Object.assign({},r,{anchor_ms:m.anchor_ms??r.anchor_ms,end_ms:m.end_ms??r.end_ms,clip_start_ms:m.clip_start_ms,clip_end_ms:m.clip_end_ms});
      });
      const duration=finiteMs(pinnedTarget?.duration_ms)||finiteMs(readLivePlayerState().durationMs)||undefined;
      const expanded=expandRange(refs,duration);
      if(!expanded){setStatus('넓힐 근거 시각이 없습니다.','warn');return;}
      // E10.3: NEVER modify cutIn or cutOut! Preview range only.
      previewRangeBanner.hidden=false;
      previewRangeBanner.textContent=`미리보기 범위: ${formatTimecode(expanded.in_ms)} — ${formatTimecode(expanded.out_ms)} (IN/OUT은 변경되지 않았습니다)`;
      const expectedVod=(activeCut&&activeCut.vod_sid)||vodLinkSelect.value||(pinnedTarget?.kind==='vod'?pinnedTarget.sid:null);
      const hasUnalignedOnly=entriesHasOnlyUnalignedLive(currentCutRefsList(),expectedVod);
      if(hasUnalignedOnly){
        previewRangeBanner.hidden=false;
        previewRangeBanner.textContent=`미리보기 범위: ${formatTimecode(expanded.in_ms)} — ${formatTimecode(expanded.out_ms)} (다시보기 대응 시각 미확인 · 재생 이동 보류)`;
        setStatus('다시보기 위치 대응 후 해당 VOD로 이동할 수 있습니다.','warn');
        return;
      }
      if(typeof root.CzzSeekPlayer==='function')root.CzzSeekPlayer(expanded.in_ms,expectedVod);
      setStatus('선택한 근거까지 미리보기 범위를 넓혔습니다.','ok');
    }

    function entriesHasOnlyUnalignedLive(entries,expectedVod){
      if(!entries.length)return false;
      if(!expectedVod)return entries.every(e=>isLiveManualRef(activeCut,e.ref));
      return entries.every(e=>isLiveManualRef(activeCut,e.ref)&&e.ref.aligned_ms==null);
    }

    function seekCutPreview(){
      const ms=parseTimecode(cutIn.value);
      if(ms===null){setStatus('먼저 IN 시각을 입력해 주세요.','warn');return;}
      const expectedVod=(activeCut&&activeCut.vod_sid)||vodLinkSelect.value||(pinnedTarget?.kind==='vod'?pinnedTarget.sid:null);
      if(typeof root.CzzSeekPlayer==='function'&&root.CzzSeekPlayer(ms,expectedVod))setStatus('IN 위치로 이동했습니다.','ok');
      else setStatus('현재 열린 영상이 이 컷의 원본 VOD와 일치하지 않아 재생할 수 없습니다.','warn');
    }

    function copyLastCutMeta(){
      if(!lastCopiedCutMeta){
        const fallback=cuts[cuts.length-1]?.body;
        if(!fallback){setStatus('복사할 이전 컷 정보가 없습니다.','warn');return;}
        lastCopiedCutMeta={group:fallback.group||'',purpose:fallback.purpose||'',date:fallback.date||'',pov:fallback.pov||'',topic:fallback.topic||'',role:fallback.role||'',order:(fallback.order||0)+1};
      }
      groupField.input.value=lastCopiedCutMeta.group;
      orderField.input.value=String(lastCopiedCutMeta.order||1);
      purposeField.input.value=lastCopiedCutMeta.purpose;
      dateField.input.value=lastCopiedCutMeta.date;
      povField.input.value=lastCopiedCutMeta.pov;
      topicField.input.value=lastCopiedCutMeta.topic;
      roleField.input.value=lastCopiedCutMeta.role;
      cutDirty=true;
      setStatus('이전 컷 정보를 복사하고 다음 순서를 제안했습니다.','ok');
    }

    function buildCutBodyFromForm(overrides){
      const refs=currentCutRefsList().map(entry=>{
        const copy=Object.assign({},entry.ref);
        if(copy.aligned_ms===undefined||copy.aligned_ms===null)delete copy.aligned_ms;
        return copy;
      });
      const inRaw=cutIn.value.trim(),outRaw=cutOut.value.trim();
      const inMs=inRaw===''?null:parseTimecode(inRaw);
      const outMs=outRaw===''?null:parseTimecode(outRaw);
      if(inRaw!==''&&inMs===null)throw new Error('IN 시각 형식을 확인해 주세요.');
      if(outRaw!==''&&outMs===null)throw new Error('OUT 시각 형식을 확인해 주세요.');
      const orderRaw=orderField.input.value.trim();
      const order=orderRaw===''?null:Number(orderRaw);
      const baseBody={
        refs,in_ms:inMs,out_ms:outMs,viewed:viewedInput.checked,
        review:reviewSelect.value,release:activeCut?.body?.release==='blocked'?'blocked':releaseSelect.value,
        group:groupField.input.value.trim(),order:Number.isInteger(order)?order:null,
        purpose:purposeField.input.value.trim(),date:dateField.input.value.trim(),
        pov:povField.input.value.trim(),topic:topicField.input.value.trim(),
        role:roleField.input.value.trim(),note:privateField.input.value,
        share_note:shareField.input.value,origin_url:originUrlField.input.value.trim(),
        result_url:resultUrlField.input.value.trim(),related_group:relatedField.input.value.trim(),
      };
      return Object.assign(baseBody,overrides||{});
    }

    function showConflictPanel(draftBody,latestRow,ctx){
      conflictBox.hidden=false;
      conflictBox.replaceChildren(el('strong',`다른 창에서 먼저 수정했습니다 (${ctx.item_id.slice(0,8)}) — 변경 내용을 비교해 주세요.`));
      const table=el('table','','ed-table');
      const thead=el('thead'),hr=el('tr');
      for(const h of ['항목','내 초안','최신 저장본'])hr.append(el('th',h));
      thead.append(hr);table.append(thead);
      const tbody=el('tbody');
      const fields=[['IN','in_ms'],['OUT','out_ms'],['검토','review'],['게시','release'],['묶음','group'],['순서','order'],['전달 메모','share_note'],['공개 URL','origin_url']];
      for(const [label,keyName] of fields){
        const a=draftBody[keyName],b=latestRow.body?.[keyName];
        if(JSON.stringify(a)===JSON.stringify(b))continue;
        const tr=el('tr');
        const fmt=(v)=>keyName==='in_ms'||keyName==='out_ms'?(v!=null?formatTimecode(v):'미정'):String(v??'');
        tr.append(el('td',label),el('td',fmt(a)),el('td',fmt(b)));
        tbody.append(tr);
      }
      table.append(tbody);
      const wrap=el('div','','ed-table-wrap');wrap.append(table);
      conflictBox.append(wrap);
      const actions=el('div','','ed-row');
      actions.append(
        btn('최신본 사용',()=>{loadCutIntoEditor(latestRow);setStatus('최신 버전을 불러왔습니다.','ok');},'secondary'),
        btn('내 변경 다시 적용',async()=>{
          conflictBox.hidden=true;
          await saveCut({
            bodyOverride:draftBody,
            targetCut:{item_id:ctx.item_id,version:latestRow.version,live_sid:ctx.live_sid,vod_sid:ctx.vod_sid},
          });
        },''),
        btn('초안 복사',async()=>{try{await root.navigator?.clipboard?.writeText(JSON.stringify(draftBody,null,2));}catch(e){}setStatus('초안을 복사했습니다.','ok');},'secondary')
      );
      conflictBox.append(actions);
    }

    async function saveCut(opts){
      opts=opts||{};
      const targetCut=opts.targetCut||activeCut;
      const target=targetCut?(targetCut.live_sid?{kind:'live',sid:targetCut.live_sid}:{kind:'vod',sid:targetCut.vod_sid}):pinnedTarget;
      if(!target){setStatus('기록 대상을 먼저 선택해 주세요.','warn');return null;}
      const body=opts.bodyOverride||buildCutBodyFromForm(opts.overrides);
      const liveSid=targetCut?targetCut.live_sid:(target.kind==='live'?target.sid:null);
      const vodSid=opts.targetCut?targetCut.vod_sid:(targetCut?(targetCut.vod_sid||(vodLinkSelect.value||null)):(target.kind==='vod'?target.sid:(vodLinkSelect.value||null)));
      const baseVersion=targetCut?targetCut.version:0;
      const signature=JSON.stringify({baseVersion,liveSid,vodSid,body});
      let opId,itemId;
      if(pendingCutOp&&pendingCutOp.signature===signature&&pendingCutOp.item_id===(targetCut?targetCut.item_id:pendingCutOp.item_id)){
        opId=pendingCutOp.op_id;itemId=pendingCutOp.item_id;
      }else{
        opId=makeOpId();itemId=targetCut?targetCut.item_id:makeOpId();
      }
      const command={
        op_id:opId,item_id:itemId,kind:'cut',
        action:targetCut?'update':'create',
        base_version:baseVersion,
        live_sid:liveSid,vod_sid:vodSid,body,
      };
      pendingCutOp={op_id:opId,item_id:itemId,base_version:baseVersion,live_sid:liveSid,vod_sid:vodSid,signature};
      const reqEpoch=cutEditorEpoch;
      const reqTargetKey=pinnedTarget?targetKey(pinnedTarget):'';
      try{
        const result=await editorApi('/api/editor/items',command);
        pendingCutOp=null;
        lastCopiedCutMeta={group:result.body.group||'',purpose:result.body.purpose||'',date:result.body.date||'',pov:result.body.pov||'',topic:result.body.topic||'',role:result.body.role||'',order:(result.body.order||0)+1};
        const merged=Object.assign({},result,{live_sid:liveSid,vod_sid:vodSid});
        if(cutEditorEpoch===reqEpoch&&(pinnedTarget?targetKey(pinnedTarget):'')===reqTargetKey){
          loadCutIntoEditor(merged);
        }
        setStatus(`컷을 저장했습니다 (v${result.version}).`,'ok');
        refreshTarget(false).catch(()=>{});
        return result;
      }catch(error){
        if(error&&DEFINITIVE_ERRORS.has(error.code))pendingCutOp=null;
        if(error.code==='VERSION'){
          try{
            const latest=await editorApi('/api/editor/items/'+itemId);
            showConflictPanel(body,latest,{item_id:itemId,live_sid:liveSid,vod_sid:vodSid});
          }catch(e){}
        }else if(error.code==='ORDER'){
          setStatus('같은 묶음·순서에 다른 채택 컷이 있습니다. 기존 컷을 보류하거나 번호를 바꿔 주세요.','bad');
        }else{
          setStatus(`컷 저장 실패 (${error.code||'NETWORK'}): ${error.message}`,'bad');
        }
        return null;
      }
    }

    async function blockCurrentCut(){
      if(!activeCut){setStatus('먼저 컷을 저장한 뒤 게시 제외를 선택해 주세요.','warn');return;}
      const reason=privateField.input.value.trim();
      if(!reason){setStatus('게시 제외 사유를 내 메모에 입력해 주세요.','warn');privateField.input.focus();return;}
      await saveCut({bodyOverride:{release:'blocked',review:'excluded',note:reason}});
    }

    async function unblockCurrentCut(){
      if(!activeCut)return;
      // E12: explicit unblock is separate from acceptance!
      await saveCut({bodyOverride:{release:'unchecked',review:'excluded'}});
    }

    async function deleteCurrentCut(){
      if(!activeCut)return;
      const command={
        op_id:makeOpId(),item_id:activeCut.item_id,kind:'cut',action:'delete',
        base_version:activeCut.version,live_sid:activeCut.live_sid,vod_sid:activeCut.vod_sid,body:{},
      };
      try{
        await editorApi('/api/editor/items',command);
        activeCut=null;cutDirty=false;setStatus('컷을 삭제했습니다.','ok');
        await refreshTarget(false);openNewCutFromSelected();
      }catch(error){setStatus(error.message,'bad');}
    }

    async function restoreCurrentCut(){
      if(!activeCut)return;
      const fromV=Number(restoreVerField.input.value);
      if(!fromV)return;
      const command={
        op_id:makeOpId(),item_id:activeCut.item_id,kind:'cut',action:'restore',
        base_version:activeCut.version,live_sid:activeCut.live_sid,vod_sid:activeCut.vod_sid,
        body:{from_version:fromV},
      };
      try{
        const res=await editorApi('/api/editor/items',command);
        loadCutIntoEditor(Object.assign({},res,{live_sid:activeCut.live_sid,vod_sid:activeCut.vod_sid}));
        setStatus(`v${fromV} 내용으로 복원했습니다. 재생 확인 후 다시 채택해 주세요.`,'ok');
        refreshTarget(false).catch(()=>{});
      }catch(error){setStatus(error.message,'bad');}
    }

    async function createVodTimeline(){
      if(!pinnedTarget||pinnedTarget.kind!=='vod')return;
      try{
        const res=await editorApi('/api/timelines',{session_id:pinnedTarget.sid});
        setStatus('통합 타임라인을 생성했습니다.','ok');
        if(root.CzzV2?.show)await root.CzzV2.show(res.id);
      }catch(error){setStatus(error.message,'bad');}
    }

    // Export Preview & Approval
    async function generatePreview(){
      invalidatePreview();
      exportStatus.textContent='미리보기 생성 중…';
      const reqGen=previewGeneration;
      const reqMode=modeSelect.value;
      const reqGroup=groupInput.value.trim()||null;
      try{
        const preview=await editorApi('/api/editor/exports/preview',{mode:reqMode,group:reqGroup});
        if(reqGen!==previewGeneration||modeSelect.value!==reqMode||(groupInput.value.trim()||null)!==reqGroup)return;
        lastPreview=preview;lastPreviewOpId=makeOpId();approveButton.disabled=!preview.rows.length;
        const totalMs=preview.rows.reduce((sum,r)=>sum+(r.duration_ms||0),0);
        exportSummary.replaceChildren(
          el('span',`전달 대상 ${preview.rows.length}컷`,'ed-pill ok'),
          el('span',`총 ${formatTimecode(totalMs)}`,'ed-pill'),
          el('span',`보류 묶음 ${preview.blocked_groups.length}개`,'ed-pill '+(preview.blocked_groups.length?'warn':''))
        );
        blockedWrap.replaceChildren();
        const reasons={release_not_cleared:'게시 가능 여부 미확인',unresolved_ref:'근거 확인 필요',
          invalid_cut:'원본·재생 확인·IN/OUT·순서 확인 필요',duplicate_order:'같은 순서의 컷이 여러 개 있음'};
        for(const b of preview.blocked_groups){
          const msg=b.reason==='hidden_session'
            ?`묶음 "${b.group}" 보류: 숨긴 회차 ${b.hidden_session_count}개에 채택 컷 ${b.hidden_cut_count}개가 있어 전체 ${b.blocked_cut_count}컷을 보류했습니다.`
            :`묶음 "${b.group}" 보류: ${(b.reasons||[b.reason]).map(r=>reasons[r]||r).join(', ')} (${b.blocked_cut_count||0}컷)`;
          blockedWrap.append(el('p',msg,'ed-status warn'));
        }
        tableWrap.replaceChildren();
        const table=el('table','','ed-table');
        const thead=el('thead'),hr=el('tr');
        for(const col of preview.columns||[])hr.append(el('th',col));
        thead.append(hr);table.append(thead);
        const tbody=el('tbody');
        for(const row of preview.rows||[]){
          const tr=el('tr');
          for(const cell of row.cells||[])tr.append(el('td',cell));
          tbody.append(tr);
        }
        table.append(tbody);tableWrap.append(table);
        exportStatus.textContent=preview.rows.length?'컷 순서와 IN/OUT을 확인한 뒤 내보내기를 승인해 주세요.':'전달할 컷이 없습니다. 채택 상태와 묶음을 확인해 주세요.';
      }catch(error){
        if(reqGen===previewGeneration)exportStatus.textContent=error.message;
      }
    }

    async function approveExport(){
      if(!lastPreview){setStatus('먼저 미리보기를 생성해 주세요.','warn');return;}
      const opId=lastPreviewOpId||makeOpId();lastPreviewOpId=opId;
      const gen=++exportGeneration;approveButton.disabled=true;
      exportLinks.replaceChildren();exportStatus.textContent='내보내기 승인됨…';
      try{
        await editorApi('/api/editor/exports',{op_id:opId,preview_id:lastPreview.preview_id});
        if(gen!==exportGeneration)return;
        await pollExport(opId,gen);
      }catch(error){
        if(gen!==exportGeneration)return;
        if(error.code==='EXPORT_STALE'){
          invalidatePreview();
          exportStatus.textContent='편집 내용이나 숨김 상태가 바뀌었거나 시간이 지났습니다. 미리보기를 다시 생성해 주세요.';
        }else{
          approveButton.disabled=false;
          exportStatus.textContent=error.message;
        }
      }
    }

    async function pollExport(opId,gen){
      const result=await editorApi('/api/editor/exports/'+opId);
      if(gen!==exportGeneration)return;
      if(result.state==='exporting'){
        exportStatus.textContent='내보내기 파일 생성 중…';
        setTimeout(()=>pollExport(opId,gen).catch(e=>{
          if(gen===exportGeneration){exportStatus.textContent=e.message;approveButton.disabled=false;}
        }),300);
        return;
      }
      if(result.state!=='completed'){
        exportStatus.textContent=result.error||'내보내기를 완료하지 못했습니다.';
        return;
      }
      const count=result.counts?.rows??result.row_count;
      if(count!==lastPreview.rows.length||result.through_seq!==lastPreview.through_seq){
        invalidatePreview();exportStatus.textContent='승인한 컷과 출력 결과가 다릅니다. 미리보기를 다시 생성해 주세요.';return;
      }
      exportStatus.textContent=`편집표 내보내기 완료 (${count}컷)`;
      exportLinks.replaceChildren();
      const token=currentToken();
      for(const file of result.files||[]){
        const a=el('a',file,'download');
        a.href=`/files/editor/${opId}/${file}?key=${encodeURIComponent(token)}`;
        a.download='';exportLinks.append(a);
      }
      if(count)showTimelineExport(lastPreview.rows,gen);
    }

    function showTimelineExport(rows,gen){
      nlePanel.hidden=false;
      const status=el('p','','ed-small');status.setAttribute('role','status');
      const setMessage=(text,error=false)=>{
        status.className=error?'ed-status bad':'ed-small';
        status.textContent=text;
      };
      const mac=/Mac/.test(root.navigator.platform);
      nlePanel.append(el('strong','초벌 편집 · Premiere / Final Cut Pro'),
        el('p','묶음마다 Premiere 시퀀스와 Final Cut Pro 프로젝트를 하나씩 만듭니다. 같은 묶음에는 FPS가 같은 고정 프레임 레이트 원본을 연결하세요.','ed-small'),
        el('p',mac?'Mac에서 원본을 선택하면 ffprobe가 설치된 경우 영상·오디오 정보와 시작 타임코드를 읽습니다. 직접 입력할 때는 파일 속성을 확인하세요.':'원본 파일 경로와 영상·오디오 정보를 직접 입력하세요.','ed-small'));
      const inputs=new Map();
      const make=btn('두 형식 만들기',()=>{
        clearNleLinks();
        try{
          const media=new Map();
          for(const [sid,fields] of inputs){
            const get=k=>fields[k].input.value.trim();
            media.set(sid,{path:get('path').replace(/^"(.*)"$/,'$1'),fps:get('fps'),width:Number(get('width')),height:Number(get('height')),
              channels:Number(get('channels')),sampleRate:Number(get('sampleRate')),durationMs:parseTimecode(get('duration')),
              timecode:get('timecode'),offsetMs:get('offset')===''?null:Number(get('offset'))});
          }
          const result=root.CzzNLE.build(rows,media);
          for(const [data,filename,label] of [
            [result.premiere,'CzzEdit-Premiere.xml','Premiere · XML 저장'],
            [result.finalCut,'CzzEdit-FinalCut.fcpxml','Final Cut Pro · FCPXML 저장']
          ]){
            const link=el('a',label,'download');
            link.href=URL.createObjectURL(new Blob([data],{type:'application/xml'}));
            link.download=filename;nleLinks.append(link);
          }
          setMessage(result.sequences.map(s=>`${s.name} · ${s.cuts.length}컷 · ${s.length}프레임`).join(' / ')
            +' — Premiere: 파일 → 가져오기 · Final Cut Pro: 파일 → 가져오기 → XML');
        }catch(error){clearNleLinks();setMessage(error.message,true);}
      });
      make.className='';
      const changed=()=>{clearNleLinks();setMessage('원본 설정을 확인하고 두 형식을 만들어 주세요.');};
      nlePanel.oninput=changed;
      for(const row of rows){
        const sid=row.vod_sid;
        if(inputs.has(sid))continue;
        const box=el('div','','ed-item');
        const title=targets.get('vod:'+sid)?.title;
        box.append(el('strong',`VOD ${row.video_id||sid||'미연결'}${title?' · '+title:''}`));
        const fields={
          path:makeField(mac?'원본 전체 경로 · Finder에서 ⌥⌘C로 복사':'원본 전체 경로'),
          fps:makeField('원본 FPS','select',[['','선택'],...root.CzzNLE.rates.map(r=>[r,r])]),
          width:makeField('너비 (px)','number'),height:makeField('높이 (px)','number'),
          channels:makeField('오디오','select',[['2','스테레오'],['1','모노'],['0','없음']]),
          sampleRate:makeField('샘플 레이트 (Hz)','select',root.CzzNLE.sampleRates.map(n=>[n,n])),
          duration:makeField('파일 길이 (시:분:초.밀리초)'),timecode:makeField('파일 시작 타임코드'),
          offset:makeField('파일 시차 (ms)','number')
        };
        inputs.set(sid,fields);
        fields.path.input.placeholder=/Win/.test(root.navigator.platform)?'D:\\Media\\방송.mp4':'/Volumes/Media/방송.mp4';
        fields.path.input.autocomplete='off';
        const fill=({fps='',width=1920,height=1080,channels=2,sampleRate=48000,durationMs=row.source_duration_ms,timecode='00:00:00:00'})=>{
          for(const [key,value] of Object.entries({fps,width,height,channels,sampleRate,duration:formatTimecode(durationMs),timecode,offset:0})){
            fields[key].input.value=String(value);
          }
        };
        fill({});
        const choose=btn('Mac에서 원본 선택',async()=>{
          const controls=nlePanel.querySelectorAll('button, input, select');
          for(const control of controls)control.disabled=true;
          setMessage('Mac에서 해당 방송의 원본 파일을 선택해 주세요.');
          try{
            const selection=await editorApi('/api/editor/pick-media',{}, {signal:AbortSignal.timeout(125000)});
            if(gen!==exportGeneration)return;
            if(selection.cancelled){setMessage('파일 선택을 취소했습니다.');return;}
            clearNleLinks();
            fill({});
            fields.path.input.value=selection.path;
            if(!selection.probe){setMessage(selection.reason,true);return;}
            const info=root.CzzNLE.fromProbe(selection.probe);
            fill(info);
            setMessage('영상 정보를 불러왔습니다. 시차와 원본을 확인해 주세요.');
          }catch(error){
            if(gen===exportGeneration)setMessage(error.message,true);
          }finally{for(const control of controls)control.disabled=false;}
        });
        const fileRow=el('div','','ed-row');fileRow.append(fields.path.wrap);
        if(mac)fileRow.append(choose);
        const grid=el('div','','ed-grid');
        for(const [key,field] of Object.entries(fields))if(key!=='path')grid.append(field.wrap);
        box.append(fileRow,grid);nlePanel.append(box);
      }
      nlePanel.append(el('p','시작 타임코드는 파일 첫 프레임의 값입니다. 값이 없으면 00:00:00:00으로 둡니다. 파일 시차는 VOD와 시작 부분이 다를 때만 바꾸세요. 예: 앞 5초를 잘라낸 파일은 −5000ms입니다.','ed-small'),
        el('p','XML에는 원본 경로와 전달 메모가 들어갑니다. 다른 컴퓨터에서는 원본 영상도 함께 전달하고 경로가 달라지면 미디어를 다시 연결하세요.','ed-small'),
        make,status,nleLinks);
    }

    // External Sync Hooks
    function syncTargets(list,kind,detail){
      const seen=new Set();
      for(const item of Array.isArray(list)?list:[]){
        const sid=item.id||item.sid;if(!sid)continue;
        seen.add(kind+':'+sid);
        const keyName=kind+':'+sid,old=targets.get(keyName)||{};
        const merged=Object.assign({},old,item,{
          kind,sid,title:item.title||old.title||sid,
          state:item.state||old.state,
          basis:item.time_basis||item.basis||old.basis||(kind==='live'?'capture_elapsed':'video_playback_ms'),
          origin_ms:item.origin_ms!==undefined?item.origin_ms:old.origin_ms,
          watermark_ms:item.watermark_ms!==undefined?item.watermark_ms:old.watermark_ms,
          gaps:item.gaps!==undefined?item.gaps:old.gaps,
          duration_ms:item.reported_duration_ms||item.duration_ms||old.duration_ms,
        });
        targets.set(keyName,merged);
        if(pinnedTarget&&pinnedTarget.kind===kind&&pinnedTarget.sid===sid)pinnedTarget=merged;
      }
      if(detail&&detail.id&&kind==='live'){
        const keyName='live:'+detail.id,old=targets.get(keyName)||{kind:'live',sid:detail.id};
        const merged=Object.assign({},old,detail,{kind:'live',sid:detail.id,basis:detail.time_basis||old.basis||'capture_elapsed'});
        targets.set(keyName,merged);
        if(pinnedTarget&&pinnedTarget.kind==='live'&&pinnedTarget.sid===detail.id)pinnedTarget=merged;
      }
      // Drop entries that disappeared from the visible session list (hidden!)
      if(Array.isArray(list)){
        for(const [k,v] of [...targets.entries()]){
          if(v.kind===kind&&!seen.has(k)){
            targets.delete(k);
            if(pinnedTarget&&pinnedTarget.kind===kind&&pinnedTarget.sid===v.sid){
              pinnedTarget=null;openRangeItem=null;marks=[];cuts=[];timelineItems=[];timelineMeta=null;
              setStatus('고정했던 회차가 숨겨져 고정을 해제했습니다.','warn');
            }
          }
        }
      }
      renderTargets();updateCaptureHeader();
    }

    function syncVodSessions(list,state){
      syncTargets(list,'vod',null);
      if(state)syncStatus({player:state});
    }
    function syncLiveSessions(list,body){syncTargets(list,'live',body);}
    function syncStatus(value){
      if(value&&value.player){
        playerState=Object.assign({},playerState,value.player);
        updateCaptureHeader();
      }
    }
    function onTimelineRender(current){
      if(!current)return;
      timelineMeta={id:current.id,session_id:current.body?.session_id||current.session_id,duration_ms:current.body?.duration_ms||current.duration_ms};
      timelineItems=current.body?.items||current.items||[];
      renderSources();updateCaptureHeader();
    }
    function onHistoryChange(restore){
      if(!restore){
        cutEditorEpoch++;
        targets.clear();pinnedTarget=null;openRangeItem=null;marks=[];cuts=[];
        timelineMeta=null;timelineItems=[];activeCut=null;pendingCutOp=null;selectedRefMap.clear();
        allMarksMap.clear();externalRefMeta.clear();markEditBox.hidden=true;conflictBox.hidden=true;
        cutIn.value='';cutOut.value='';viewedInput.checked=false;reviewSelect.value='pending';releaseSelect.value='unchecked';
        for(const f of [groupField,orderField,purposeField,dateField,povField,topicField,roleField,relatedField,originUrlField,resultUrlField,privateField,shareField,markEditTime,markEditEnd,markEditNote])f.input.value='';
        refsEl.replaceChildren();previewRangeBanner.hidden=true;cutDirty=false;
        invalidatePreview();renderTargets();updateBadges();renderRecent();renderSources();renderCutList();updateCaptureHeader();
        setStatus('목록을 숨겨 기록 대상 고정을 해제했습니다. 복원하면 이력을 다시 볼 수 있습니다.','warn');
      }
      return restore;
    }

    targetSelect.onchange=()=>{
      cutEditorEpoch++;
      const next=targets.get(targetSelect.value)||null;
      pinnedTarget=next;openRangeItem=null;editingMark=null;markEditBox.hidden=true;
      activeCut=null;conflictBox.hidden=true;cutDirty=false;
      marks=[];cuts=[];allMarksMap.clear();
      updateCaptureHeader();renderRecent();renderSources();renderCutList();
      if(pinnedTarget){
        setStatus(`기록 대상을 고정했습니다: ${pinnedTarget.title}`,'ok');
        refreshTarget(false).catch(()=>{});
      }else setStatus('기록 대상을 선택해 주세요.');
    };

    const onKeyDown=ev=>{
      if(!shouldHandleMarkKey(ev,{pinnedTarget,visible:!root.document?.hidden}))return;
      ev.preventDefault();
      captureNow(0);
    };
    root.document?.addEventListener?.('keydown',onKeyDown);

    const onBeforeUnload=ev=>{
      if(cutDirty||openRangeItem||queue.hasPending()||editingMark){
        ev.preventDefault();
        ev.returnValue='저장되지 않은 편집 표시가 있습니다.';
      }
    };
    root.addEventListener?.('beforeunload',onBeforeUnload);

    // Light 1s ticker for live clock display and 5s sync polling
    setInterval(updateCaptureHeader,1000);
    setInterval(()=>{if(pinnedTarget&&!root.document?.hidden)refreshTarget(false).catch(()=>{});},5000);

    renderTargets();updateCaptureHeader();renderQueue();renderSources();renderCutList();
    if(queue.hasPending())setStatus(`이전 대기 요청 ${queue.pendingCount()}건이 있습니다. 대상 확인 후 다시 보내기를 눌러 주세요.`,'warn');

    controller={
      section,syncVodSessions,syncLiveSessions,syncStatus,onTimelineRender,onHistoryChange,
      addManual,refreshMarks:()=>refreshTarget(false),
      isActiveEditing:()=>Boolean(pinnedTarget||activeCut||editingMark||cutDirty||openRangeItem||queue.hasPending()),
      get pinnedTarget(){return pinnedTarget;},
      get marks(){return marks.slice();},
      get cuts(){return cuts.slice();},
      get queue(){return queue;},
      captureNow,captureTyped,captureRangeToggle,
    };
    return controller;
  }

  return {
    parseTimecode,formatTimecode,shouldHandleMarkKey,resolvePick,overlaps,expandRange,
    createQueue,mergeSources,aiPayload,editorApi,makeOpId,mount,
    syncVodSessions:(...args)=>controller?.syncVodSessions(...args),
    syncLiveSessions:(...args)=>controller?.syncLiveSessions(...args),
    syncStatus:(...args)=>controller?.syncStatus(...args),
    onTimelineRender:(...args)=>controller?.onTimelineRender(...args),
    onHistoryChange:(...args)=>controller?.onHistoryChange(...args),
    addManual:(...args)=>controller?.addManual(...args),
    isActiveEditing:()=>Boolean(controller?.isActiveEditing?.()),
  };
});
