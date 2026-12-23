// Run after a locked offline wisp-cli build, with an existing Playwright and Chromium.
const {chromium}=require('playwright');
const assert=require('node:assert/strict');
const fs=require('node:fs'), os=require('node:os'), path=require('node:path');
const http=require('node:http');
const {spawn,execFileSync}=require('node:child_process');
const {once}=require('node:events');

const wispBin=path.resolve('target/debug/wisp');
const root=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-web-'));
const stateRoot=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-web-state-'));
const fixturePath=path.join(stateRoot,'contrib.json');
// One fixture, two consumers: the Rust production-path test and this
// browser pass assert on the same declared kinds, so a drift in either
// one cannot quietly shrink the other's coverage.
fs.copyFileSync(path.resolve('crates/cli/tests/fixtures/contrib.json'),fixturePath);
const demoEnv={
  ...process.env,
  HOME:stateRoot,
  WISP_CONFIG_FILE:path.join(stateRoot,'config'),
  WISP_PROJECT_CONFIG_FILE:path.join(stateRoot,'project-config'),
  WISP_CREDENTIALS_FILE:path.join(stateRoot,'no-creds.env'),
  WISP_WEB_STATE_DIR:path.join(stateRoot,'web-state'),
  WISP_WEB_CONTRIB_FIXTURE:fixturePath,
  WISP_NO_OPEN:'1'
};
const server=spawn(wispBin,['web',root,'--port','0','--demo'],{stdio:['ignore','pipe','inherit'],env:demoEnv});

function startMockOpenAI(holdThird){
  let turn=0;
  const responses=[
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-web-1","function":{"name":"tool/shell","arguments":"{\\"command\\":\\"printf chrome_ok\\"}"}}]},"finish_reason":null}]}\n\n'+
    'data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}\n\n'+
    'data: {"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}\n\n'+
    'data: [DONE]\n\n',
    'data: {"choices":[{"delta":{"content":"Approved in Chromium!"},"finish_reason":null}]}\n\n'+
    'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'+
    'data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":6,"total_tokens":18}}\n\n'+
    'data: [DONE]\n\n'
  ];
  const srv=http.createServer((req,res)=>{
    let body='';
    req.on('data',chunk=>{body+=chunk;});
    req.on('end',async()=>{
      if(req.url.startsWith('/v1/models')){
        res.writeHead(200,{'Content-Type':'application/json'});
        res.end(JSON.stringify({object:'list',data:[{id:'gpt-4o-mini',object:'model'}]}));
      } else if(req.url.startsWith('/v1/chat/completions')){
        const index=turn++;
        if(index===2 && holdThird) await holdThird();
        const sse=index===2 && holdThird
          ? responses[0].replace('call-web-1','call-held').replace('printf chrome_ok','printf unexpected > held-marker')
          : responses[Math.min(index,responses.length-1)];
        res.writeHead(200,{'Content-Type':'text/event-stream'});
        res.end(sse);
      } else {
        res.writeHead(404); res.end();
      }
    });
  });
  return new Promise(resolve=>srv.listen(0,'127.0.0.1',()=>resolve({srv,port:srv.address().port})));
}

function startMockGemini(){
  const seen=[];
  const sse=
    'data: {"candidates":[{"content":{"parts":[{"text":"Gemini routed from Chromium!"}],"role":"model"}}]}\n\n'+
    'data: {"candidates":[{"content":{"parts":[],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":5,"totalTokenCount":10}}\n\n';
  const srv=http.createServer((req,res)=>{
    let body='';
    req.on('data',chunk=>{body+=chunk;});
    req.on('end',()=>{
      if(req.url.startsWith('/v1beta/models') && req.method==='GET'){
        res.writeHead(200,{'Content-Type':'application/json'});
        res.end(JSON.stringify({models:[{name:'models/gemini-2.5-flash'}]}));
      } else if(req.url.includes(':streamGenerateContent')){
        seen.push(req.url);
        res.writeHead(200,{'Content-Type':'text/event-stream'});
        res.end(sse);
      } else {
        res.writeHead(404); res.end();
      }
    });
  });
  return new Promise(resolve=>srv.listen(0,'127.0.0.1',()=>resolve({srv,port:srv.address().port,seen})));
}

async function assertViewportGeometry(page,label){
  const check=await page.evaluate(()=>{
    const sw=document.documentElement.scrollWidth;
    const iw=window.innerWidth;
    const brokenImgs=[...document.querySelectorAll('img')]
      .filter(img=>img.offsetParent!==null && (!img.complete || img.naturalWidth===0))
      .map(img=>img.src);
    const badButtons=[...document.querySelectorAll('nav button, #menu, #composer button')]
      .filter(el=>{
        const cs=getComputedStyle(el);
        const nav=el.closest('nav');
        if(nav && getComputedStyle(nav).display==='none') return false;
        if(el.hidden || el.closest('[hidden]')) return false;
        return cs.display!=='none' && cs.visibility!=='hidden';
      })
      .map(el=>{
        const r=el.getBoundingClientRect();
        return {id:el.id||el.className,w:r.width,h:r.height,left:r.left,right:r.right};
      })
      .filter(b=>b.w<=0 || b.h<=0 || b.left<-1 || b.right>iw+1);
    return {sw,iw,brokenImgs,badButtons};
  });
  assert(check.sw<=check.iw,`${label}: scrollWidth ${check.sw} > innerWidth ${check.iw}`);
  assert.deepEqual(check.brokenImgs,[],`${label}: broken images`);
  assert.deepEqual(check.badButtons,[],`${label}: clipped/zero buttons: ${JSON.stringify(check.badButtons)}`);
}

async function runMultiProviderGeminiSmoke(browser){
  const oa=await startMockOpenAI();
  const gm=await startMockGemini();
  const appDir=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-web-multi-'));
  const projDir=path.join(appDir,'repo');
  const sessionRoot=path.join(projDir,'.wisp-chat');
  fs.mkdirSync(projDir,{recursive:true});
  const credsPath=path.join(appDir,'credentials.env');
  fs.writeFileSync(
    credsPath,
    `WISP_PROVIDER_OPENAI_API_KEY=sk-multi-oa\nWISP_PROVIDER_OPENAI_BASE_URL=http://127.0.0.1:${oa.port}/v1\n`+
    `WISP_PROVIDER_GEMINI_API_KEY=AIza-multi-gm\nWISP_PROVIDER_GEMINI_BASE_URL=http://127.0.0.1:${gm.port}\n`,
    {mode:0o600}
  );
  const now=Math.floor(Date.now()/1000);
  fs.writeFileSync(path.join(appDir,'catalog-openai.json'),JSON.stringify({ids:['gpt-4o-mini','gpt-4o'],fetched_at:now,source:'loopback'}));
  fs.writeFileSync(path.join(appDir,'catalog-gemini.json'),JSON.stringify({ids:['gemini-2.5-flash'],fetched_at:now,source:'loopback'}));
  const env={
    ...process.env,
    HOME:appDir,
    WISP_CONFIG_FILE:path.join(appDir,'config'),
    WISP_PROJECT_CONFIG_FILE:path.join(appDir,'project-config'),
    WISP_CREDENTIALS_FILE:credsPath,
    WISP_WEB_STATE_DIR:path.join(appDir,'web-state'),
    WISP_NO_OPEN:'1'
  };
  execFileSync(wispBin,['exec','--demo','--session-root',sessionRoot,'--','seed'],{cwd:projDir,env});
  const webSrv=spawn(wispBin,['web',appDir,'--port','0'],{stdio:['ignore','pipe','inherit'],env});
  try {
    const [line]=await once(webSrv.stdout,'data');
    const [origin,token]=line.toString().match(/http:\/\/\S+/)[0].split('/#');
    const page=await browser.newPage({viewport:{width:1280,height:800}});
    page.setDefaultTimeout(10000);
    await page.goto(origin+'/#'+token);
    await page.waitForSelector('#prompt:enabled');
    await page.waitForSelector('#model:has-text("Select model")');
    assert.equal(await page.locator('#model .state-dot.done').count(),0);
    await page.locator('#model').click();
    await page.waitForSelector('#panel-title:has-text("Models · ChatGPT, Gemini, Claude & Providers")');
    await page.waitForSelector('#panel .provider-title:has-text("OpenAI")');
    await page.waitForSelector('#panel .provider-title:has-text("Gemini")');
    await page.waitForSelector('#panel .provider-title:has-text("Anthropic (Claude)")');
    await page.locator('#panel button.model-chip:has-text("Gemini 2.5 Flash")').click();
    await page.waitForSelector('dialog:not([open])',{state:'attached'});
    await page.waitForSelector('#model:has-text("gemini-2.5-flash")');
    await page.fill('#prompt','Route to Gemini from Chrome');
    await page.press('#prompt','Enter');
    await page.waitForSelector('article.assistant:has-text("Gemini routed from Chromium!")');
    await page.waitForSelector('#composer[data-state="completed"]');
    assert(gm.seen.some(u=>u.includes('gemini-2.5-flash:streamGenerateContent')),`expected gemini route, saw ${gm.seen}`);
    await page.close();
  } finally {
    webSrv.kill();
    oa.srv.close();
    gm.srv.close();
    fs.rmSync(appDir,{recursive:true,force:true});
  }
}

async function runSubqAndPiBridgeSmoke(browser){
  let turn=0;
  const seenModels=[];
  const srv=http.createServer((req,res)=>{
    let body='';
    req.on('data',chunk=>{body+=chunk;});
    req.on('end',()=>{
      if(req.url.startsWith('/v1/chat/completions')){
        try { seenModels.push(JSON.parse(body).model); } catch {}
        if(turn===0){
          turn+=1;
          const sse=
            'data: {"choices":[{"delta":{"content":"SubQ Savant routed from Chromium!"},"finish_reason":null}]}\n\n'+
            'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'+
            'data: {"choices":[],"usage":{"prompt_tokens":6,"completion_tokens":5,"total_tokens":11}}\n\n'+
            'data: [DONE]\n\n';
          res.writeHead(200,{'Content-Type':'text/event-stream'});
          res.end(sse);
        } else {
          res.writeHead(401,{'Content-Type':'application/json'});
          res.end(JSON.stringify({error:{message:'Invalid bridged token check'}}));
        }
      } else {
        res.writeHead(404); res.end();
      }
    });
  });
  const port=await new Promise(resolve=>srv.listen(0,'127.0.0.1',()=>resolve(srv.address().port)));
  const appDir=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-web-subq-'));
  const projDir=path.join(appDir,'repo');
  const sessionRoot=path.join(projDir,'.wisp-chat');
  fs.mkdirSync(projDir,{recursive:true});
  const credsPath=path.join(appDir,'credentials.env');
  fs.writeFileSync(credsPath,'',{mode:0o600});
  const subqKeyPath=path.join(appDir,'subq-key');
  fs.writeFileSync(subqKeyPath,'sk-smoke-subq-only\n',{mode:0o600});
  const piAuthPath=path.join(appDir,'pi-auth.json');
  fs.writeFileSync(piAuthPath,JSON.stringify({openrouter:{type:'api_key',key:'sk-smoke-or-only'}}),{mode:0o600});
  const piModelsPath=path.join(appDir,'pi-models.json');
  fs.writeFileSync(piModelsPath,JSON.stringify({
    providers:{
      subq:{baseUrl:`http://127.0.0.1:${port}/v1`,api:'openai-completions',models:[{id:'subq-savant-latest',name:'SubQ Savant Latest',reasoning:true}]},
      openrouter:{baseUrl:`http://127.0.0.1:${port}/v1`,api:'openai-completions',models:[{id:'meta/muse-ember-1.1:free'}]}
    }
  }));
  const env={
    ...process.env,
    HOME:appDir,
    WISP_CONFIG_FILE:path.join(appDir,'config'),
    WISP_PROJECT_CONFIG_FILE:path.join(appDir,'project-config'),
    WISP_CREDENTIALS_FILE:credsPath,
    WISP_SUBQ_KEY_FILE:subqKeyPath,
    WISP_PI_AUTH_FILE:piAuthPath,
    WISP_PI_MODELS_FILE:piModelsPath,
    WISP_WEB_STATE_DIR:path.join(appDir,'web-state'),
    WISP_NO_OPEN:'1'
  };
  execFileSync(wispBin,['exec','--demo','--session-root',sessionRoot,'--','seed'],{cwd:projDir,env});
  const webSrv=spawn(wispBin,['web',appDir,'--port','0'],{stdio:['ignore','pipe','inherit'],env});
  try {
    const [line]=await once(webSrv.stdout,'data');
    const [origin,token]=line.toString().match(/http:\/\/\S+/)[0].split('/#');
    const page=await browser.newPage({viewport:{width:1280,height:800}});
    page.setDefaultTimeout(10000);
    await page.goto(origin+'/#'+token);
    await page.waitForSelector('#prompt:enabled');
    await page.locator('#model').click();
    await page.waitForSelector('#panel-title:has-text("Models · ChatGPT, Gemini, Claude & Providers")');
    await page.waitForSelector('#panel .provider-title:has-text("SubQ (Savant)")');
    await page.waitForSelector('#panel .provider-title:has-text("OpenRouter")');
    await page.waitForSelector('#panel .provider-title:has-text("Anthropic (Claude)")');
    await page.fill('#panel input.model-filter','savant');
    await page.locator('#panel button.model-chip:has-text("SubQ Savant Latest")').click();
    await page.waitForSelector('dialog:not([open])',{state:'attached'});
    await page.waitForSelector('#model:has-text("subq-savant-latest")');
    await page.fill('#prompt','Test SubQ Savant');
    await page.press('#prompt','Enter');
    await page.waitForSelector('article.assistant:has-text("SubQ Savant routed from Chromium!")');
    await page.waitForSelector('#composer[data-state="completed"]');
    await page.fill('#prompt','Trigger 401 failure card');
    await page.press('#prompt','Enter');
    await page.waitForSelector('.card.provider-error:has-text("Provider error · subq")');
    await page.waitForSelector('.card.provider-error button:has-text("Configure provider")');
    await page.waitForSelector('.card.provider-error button:has-text("Switch model")');
    await page.waitForFunction(()=>{
      const s=document.getElementById('scroll');
      return s.scrollHeight-s.scrollTop-s.clientHeight<=6;
    });
    const errStyle=await page.evaluate(()=>{
      const el=document.querySelector('.card.provider-error');
      const cs=getComputedStyle(el);
      return {radius:cs.borderRadius,leftWidth:cs.borderLeftWidth,leftColor:cs.borderLeftColor};
    });
    assert.equal(errStyle.radius,'0px');
    assert.equal(errStyle.leftWidth,'2px');
    assert.equal(errStyle.leftColor,'rgb(248, 113, 113)');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'error.png')});
    assert.deepEqual(seenModels,['subq-savant-latest','subq-savant-latest']);
    await page.locator('.card.provider-error button:has-text("Configure provider")').first().click();
    await page.waitForSelector('#panel-title:has-text("Models · ChatGPT, Gemini, Claude & Providers")');
    await page.locator('#panel .picker-rail-btn:has-text("Anthropic (Claude)")').click();
    await page.locator('#panel button.picker-connect-btn:has-text("Connect")').click();
    await page.fill('#panel input[aria-label="Anthropic (Claude) API key"]','sk-ant-smoke-only');
    await page.locator('#panel button.picker-auth-primary:has-text("Save key")').click();
    await page.waitForSelector('#panel .provider-group:has-text("Anthropic (Claude)") .pill:has-text("API key")');
    assert(!(await page.content()).includes('sk-ant-smoke-only'));
    await page.locator('#panel button.picker-connect-btn:has-text("Manage key")').click();
    await page.locator('#panel button.picker-auth-danger:has-text("Disconnect")').click();
    await page.waitForSelector('#panel .provider-group:has-text("Anthropic (Claude)") .pill:has-text("Needs login")');
    await page.close();
  } finally {
    webSrv.kill();
    srv.close();
    fs.rmSync(appDir,{recursive:true,force:true});
  }
}

async function checkComposer(page) {
  const style=await page.evaluate(()=>{
    const composer=getComputedStyle(document.querySelector('#composer'));
    return {radius:composer.borderRadius, colors:[composer.borderColor]};
  });
  assert.equal(style.radius,'0px');
  for(const color of style.colors) assert(!/rgba?\((248, 113, 113|251, 191, 36)/.test(color),color);
}

async function checkTimelineColor(page,state,color){
  const viewport=page.viewportSize();
  await page.setViewportSize({width:390,height:460});
  const mark=page.locator('#timeline button:last-child[data-state="'+state+'"]');
  await mark.waitFor();
  await page.waitForFunction(([state,color])=>{
    const el=document.querySelector('#timeline button:last-child');
    return el?.dataset.state===state && getComputedStyle(el).color===color;
  },[state,color]);
  assert((await page.locator('#scroll').evaluate(el=>getComputedStyle(el).scrollbarColor)).includes('rgb(20, 184, 196)'));
  await page.setViewportSize(viewport);
}

async function runApprovalSmoke(browser){
  let release, arrived;
  const ready=new Promise(resolve=>{arrived=resolve;});
  const hold=new Promise(resolve=>{release=resolve;});
  const {srv,port}=await startMockOpenAI(()=>{arrived();return hold;});
  const appDir=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-web-appr-'));
  const projDir=path.join(appDir,'repo');
  const sessionRoot=path.join(projDir,'.wisp-chat');
  fs.mkdirSync(projDir,{recursive:true});
  const credsPath=path.join(appDir,'credentials.env');
  fs.writeFileSync(credsPath,`WISP_PROVIDER_OPENAI_API_KEY=sk-smoke\nWISP_PROVIDER_OPENAI_BASE_URL=http://127.0.0.1:${port}/v1\n`,{mode:0o600});
  fs.writeFileSync(path.join(appDir,'catalog-openai.json'),JSON.stringify({ids:['gpt-4o-mini'],fetched_at:Math.floor(Date.now()/1000),source:'loopback'}));
  const env={
    ...process.env,
    HOME:appDir,
    WISP_CONFIG_FILE:path.join(appDir,'config'),
    WISP_PROJECT_CONFIG_FILE:path.join(appDir,'project-config'),
    WISP_CREDENTIALS_FILE:credsPath,
    WISP_WEB_STATE_DIR:path.join(appDir,'web-state'),
    WISP_NO_OPEN:'1'
  };
  execFileSync(wispBin,['exec','--session-root',sessionRoot,'--','/policy ask'],{cwd:projDir,env});
  const webSrv=spawn(wispBin,['web',appDir,'--port','0'],{stdio:['ignore','pipe','inherit'],env});
  try {
    const [line]=await once(webSrv.stdout,'data');
    const [origin,token]=line.toString().match(/http:\/\/\S+/)[0].split('/#');
    const page=await browser.newPage({viewport:{width:1280,height:800}});
    page.setDefaultTimeout(10000);
    await page.goto(origin+'/#'+token);
    await page.waitForSelector('#prompt:enabled');
    await page.waitForSelector('#settings[data-policy="ask"]');
    await page.fill('#prompt','run shell check');
    await page.press('#prompt','Enter');
    await page.waitForSelector('#approval:visible');
    assert.equal(await page.getAttribute('#composer','data-state'),'waiting');
    await checkComposer(page);
    await checkTimelineColor(page,'waiting','rgb(251, 191, 36)');
    assert.equal(await page.locator('#approval .approval-root').textContent(),'Working directory · '+fs.realpathSync(projDir));
    const allowOnce=await page.locator('#approval .approve:not(.yolo)').elementHandle();
    await allowOnce.focus();
    await page.waitForResponse(r=>r.url().includes('/api/v0/run?'));
    await page.waitForResponse(r=>r.url().includes('/api/v0/events?'));
    assert(await allowOnce.evaluate(b=>b.isConnected && document.activeElement===b),'polling replaced the focused approval');
    const cardText=await page.locator('#approval').textContent();
    assert(cardText.includes('tool/shell') && cardText.includes('chrome_ok'),cardText);
    const overlap=await page.evaluate(()=>{
      const dockRect=document.getElementById('dock').getBoundingClientRect();
      const scrollRect=document.getElementById('scroll').getBoundingClientRect();
      const jb=document.getElementById('jump-bottom');
      const jbRect=jb.hidden?null:jb.getBoundingClientRect();
      return {dockTop:dockRect.top,scrollBottom:scrollRect.bottom,jbRect};
    });
    assert(overlap.scrollBottom<=overlap.dockTop+1,`scroll overlaps dock: ${JSON.stringify(overlap)}`);
    if(overlap.jbRect) assert(overlap.jbRect.bottom<=overlap.dockTop+1,`jump-bottom overlaps dock: ${JSON.stringify(overlap)}`);
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'approval.png')});
    await page.locator('#approval button:has-text("Approve & enable YOLO")').click();
    await page.waitForSelector('article.assistant:has-text("Approved in Chromium!")');
    await page.waitForSelector('#composer[data-state="completed"]');
    await page.waitForSelector('#settings[data-policy="allow-explicit"]');
    await page.locator('#more').click();
    await page.locator('#open-settings').click();
    await page.locator('#tools').click();
    await page.waitForSelector('#panel .policy-card button.selected:has-text("YOLO")');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'settings-tools.png')});
    await page.locator('#close').click();
    const summaries=await page.locator('#events details summary').allTextContents();
    assert(summaries.some(s=>s.includes('tool/shell')),summaries.join('\n'));

    // Hold the provider before its first tool request in this turn.
    await page.fill('#prompt','hold until policy changes');
    await page.press('#prompt','Enter');
    let deadline;
    try {
      await Promise.race([ready,new Promise((_,reject)=>{
        deadline=setTimeout(()=>reject(new Error('Provider request missing')),15000);
      })]);
    } finally {clearTimeout(deadline);}
    await page.locator('#more').click();
    await page.locator('#open-settings').click();
    await page.locator('#tools').click();
    const change=page.waitForResponse(r=>r.url().includes('/api/v0/policy?'));
    await page.locator('#panel .policy-card button:has-text("Deny tools")').click();
    const receipt=await (await change).json();
    assert.equal(receipt.active_policy,'allow-explicit');
    assert.equal(receipt.next_policy,'deny');
    release();
    await page.waitForSelector('#composer[data-state="interrupted"]');
    await page.waitForSelector('#settings[data-policy="deny"]');
    await checkComposer(page);
    assert(!fs.existsSync(path.join(projDir,'held-marker')));
    await page.reload();
    await page.waitForSelector('#settings[data-policy="deny"]');
    await page.waitForSelector('#composer[data-state="interrupted"]');
    await page.close();
  } finally {
    release();
    webSrv.kill();
    srv.close();
    fs.rmSync(appDir,{recursive:true,force:true});
  }
}

async function runCodingSmoke(browser) {
  const capture=async(page,name)=>{if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,name+'.png')});};
  const home=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-coding-web-'));
  const repo=path.join(home,'repo');
  fs.mkdirSync(repo);
  const creds=path.join(home,'credentials.env');
  const env={...process.env,HOME:home,WISP_NO_OPEN:'1',WISP_CREDENTIALS_FILE:creds,
    WISP_CONFIG_FILE:path.join(home,'config'),WISP_PROJECT_CONFIG_FILE:path.join(home,'project-config'),
    WISP_WEB_STATE_DIR:path.join(home,'web-state'),GIT_CONFIG_NOSYSTEM:'1'};
  const file=name=>path.join(repo,name);
  const write=(name,body)=>fs.writeFileSync(file(name),body);
  const read=name=>fs.readFileSync(file(name),'utf8');
  const git=(...args)=>execFileSync('git',args,{cwd:repo,env});
  const tool=(name,args)=>({tool_calls:[{index:0,id:'step-'+step,function:{name,arguments:JSON.stringify(args)}}]});
  const edit=name=>tool('fs/edit',{path:name,expected:'before',replacement:'after'});
  const check=()=>tool('bash/run',{command:'grep -qx after left.txt && grep -qx after right.txt && printf verified_pair'});
  let step=0, failure, workerStarted;
  const started=new Promise(resolve=>{workerStarted=resolve;});
  const plan=[
    ()=>edit('left.txt'),
    ()=>check(),
    messages=>{
      assert(messages.some(m=>m.role==='tool' && m.content.includes('exit-status(1)')),'missing failed check');
      return {content:'Right file still needs correction'};
    },
    ()=>edit('right.txt'),
    ()=>check(),
    messages=>{
      assert(messages.some(m=>m.role==='tool' && m.content.includes('verified_pair')),'missing successful verification');
      return {content:'Both files verified'};
    },
    messages=>{
      assert(messages.some(m=>m.role==='assistant' && m.content==='Both files verified'),'missing previous reply');
      return {content:'Resumed without editing'};
    }
  ];
  const srv=http.createServer((req,res)=>{
    let body='';
    req.on('data',chunk=>{body+=chunk;});
    req.on('end',()=>{
      if(req.url.startsWith('/v1/models')){
        res.writeHead(200,{'Content-Type':'application/json'});
        return res.end(JSON.stringify({object:'list',data:[{id:'gpt-4o-mini',object:'model'}]}));
      }
      try {
        if(step===plan.length){ step++; workerStarted(); return; } // Hold until Stop disconnects.
        const delta=step===plan.length+1 ? {content:'Worker evidence after resume'} : plan[step++](JSON.parse(body).messages);
        const frame=(delta,finish_reason)=>'data: '+JSON.stringify({choices:[{delta,finish_reason}]})+'\n\n';
        res.writeHead(200,{'Content-Type':'text/event-stream'});
        res.end(frame(delta,null)+frame({},delta.tool_calls?'tool_calls':'stop')+'data: [DONE]\n\n');
      } catch(err) { failure=err;res.writeHead(400);res.end('Fixture mismatch'); }
    });
  });
  let web;
  try {
    await new Promise(resolve=>srv.listen(0,'127.0.0.1',resolve));
    fs.writeFileSync(creds,'WISP_PROVIDER_OPENAI_API_KEY=sk-smoke\nWISP_PROVIDER_OPENAI_BASE_URL=http://127.0.0.1:'+srv.address().port+'/v1\n',{mode:0o600});
    fs.writeFileSync(path.join(home,'catalog-openai.json'),JSON.stringify({ids:['gpt-4o-mini'],fetched_at:Math.floor(Date.now()/1000),source:'loopback'}));
    git('init','-q');
    write('left.txt','before\n');write('right.txt','before\n');
    write('operator.txt','staged\n');git('add','operator.txt');write('operator.txt','unstaged\n');
    const index=fs.readFileSync(file('.git/index'));
    web=spawn(wispBin,['web',repo,'--port','0'],{env,cwd:repo,stdio:['ignore','pipe','inherit']});
    const [line]=await once(web.stdout,'data');
    const page=await browser.newPage();
    await page.goto(line.toString().match(/http:\/\/\S+/)[0]);
    const mode=page.locator('.setup-option input:checked');
    await mode.waitFor();
    assert.equal(await mode.inputValue(),'allow-explicit');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'setup.png')});
    await page.check('.setup-option input[value="ask"]');
    await page.click('#save-mode');
    await page.waitForSelector('#settings[data-policy="ask"]');
    await page.click('#more');
    await page.click('#open-settings');
    await page.click('#board');
    await page.waitForSelector('#panel:has-text("Durable handoff journal")');
    await page.waitForSelector('#panel:has-text("No worker tasks recorded")');
    await page.reload();
    await page.waitForSelector('#settings[data-policy="ask"]');
    assert.equal(await page.locator('dialog[open]').count(),0);
    const setup=async value=>{
      await page.click('#settings');
      await page.click('button:has-text("Run setup wizard")');
      await page.check('.setup-option input[value="'+value+'"]');
      await page.click('#save-mode');
      await page.waitForSelector('dialog[open]',{state:'detached'});
    };
    await setup('deny');
    await page.waitForSelector('#settings[data-policy="deny"]');
    await setup('allow-explicit');
    await page.waitForSelector('#settings[data-policy="allow-explicit"]');
    for(const [prompt,reply,state] of [
      ['Start the fix and run the check','Right file still needs correction','failed'],
      ['Correct the other file and verify','Both files verified','completed'],
      ['Resume the session','Resumed without editing','completed']
    ]){
      await page.waitForSelector('#prompt:enabled');
      await page.fill('#prompt',prompt);
      await page.waitForSelector('#send:enabled[aria-label="Send message"]');
      await page.press('#prompt','Enter');
      try {
        await page.waitForSelector('article.assistant:has-text("'+reply+'")');
        await page.waitForSelector('#composer[data-state="'+state+'"]');
      } catch(err) {
        throw failure || new Error('Step '+step+' · '+await page.locator('#status').textContent()+' · '+err.message);
      }
      if(state==='failed'){
        await checkComposer(page);
        await checkTimelineColor(page,'failed','rgb(248, 113, 113)');
        assert(await page.locator('.notice').isHidden());
        await page.click('#settings');
        await page.click('#journal');
        await page.waitForSelector('#panel .provider-error');
        await page.click('#close');
      }
      assert.equal(read('left.txt'),'after\n');
      assert.equal(read('right.txt'),state==='failed'?'before\n':'after\n');
      assert.equal(read('operator.txt'),'unstaged\n');
      assert.deepEqual(fs.readFileSync(file('.git/index')),index);
      if(step===6) await page.reload();
    }
    assert.equal(step,plan.length);
    write('operator.txt','concurrent change\n');
    await page.reload();
    for (const [i,name] of ['left.txt','right.txt',null].entries()) {
      await page.click(`#timeline button:nth-child(${i+1})`);
      const receipts=page.locator('.turn-trace-header .edit-receipt');
      assert.equal(await receipts.count(),name?1:0);
      if(name){
        assert((await receipts.locator('summary').textContent()).includes(name));
        await receipts.locator('summary').click();
        assert.equal(await receipts.locator('pre').innerText(),'- before\n+ after');
      }
      await page.click('#close');
    }

    // DSH-003: the trace lens narrows one turn, keeps sequence numbers, and
    // counts what it hides instead of dropping it silently.
    await page.click('#timeline button:nth-child(2)');
    const trace=page.locator('.turn-trace-header .trace-facts');
    await trace.locator('summary').click();
    await page.waitForSelector('.turn-trace-header .trace-count:has-text("facts in You #2")');
    assert.equal(await trace.locator('.trace-count').textContent().then(t=>/facts in You #2$/.test(t.trim())),true,'unfiltered count names the turn and its scope');
    const allFacts=await trace.locator('.trace-fact').count();
    assert(allFacts>0,'turn 2 records facts');
    assert.equal(await trace.locator('.trace-fact').first().textContent().then(t=>/^#\d+ · [a-z]+ · /.test(t.trim())),true,'every frame keeps its sequence number');
    await capture(page,'trace-filter-all');
    await trace.locator('.trace-kind').selectOption('edit');
    await page.waitForSelector('.turn-trace-header .trace-count:has-text("hidden by the filter")');
    const editKinds=await trace.locator('.trace-fact').allTextContents();
    assert(editKinds.every(t=>t.includes(' · edit · ')),'kind filter shows only edits: '+editKinds.join('|'));
    assert((await trace.locator('.trace-count').textContent()).includes(`${allFacts-editKinds.length} hidden`),'hidden frames are counted');
    await capture(page,'trace-filter-kind');
    await trace.locator('.trace-text').fill('no-such-fact-anywhere');
    await page.waitForSelector('.turn-trace-header .trace-count:has-text("No facts in You #2 match")');
    assert((await trace.locator('.trace-count').textContent()).includes('hidden by it'),'an empty result still reports what it hid');
    assert.equal(await trace.locator('.trace-fact').count(),0);
    await capture(page,'trace-filter-empty');
    await trace.getByRole('button',{name:'Clear filter'}).click();
    // The empty message also mentions "facts in You #2", so wait for the
    // unfiltered shape rather than a substring of the filtered one.
    await page.waitForFunction(()=>/^\d+ facts in You #2$/.test(document.querySelector('.turn-trace-header .trace-count')?.textContent?.trim()||''));
    assert.equal(await trace.locator('.trace-fact').count(),allFacts,'clearing restores every frame');
    assert.equal(await trace.locator('.trace-kind').inputValue(),'');
    assert.equal(await trace.locator('.trace-text').inputValue(),'');
    await page.click('#close');
    const openTask=async()=>{
      await page.click('#timeline button:nth-child(2)');
      await page.getByRole('button',{name:'Workers & tasks',exact:true}).filter({visible:true}).last().click();
    };
    await openTask();
    await capture(page,'board-task-controls');
    const task=page.locator('.board-task');
    const act=name=>task.getByRole('button',{name,exact:true}).click({timeout:5000});
    const settle=async state=>{
      for(let n=0;n<40;n++){
        await page.getByText('Refresh board',{exact:true}).click();
        await page.waitForSelector('#panel .board-task:not([inert] *)');
        if((await task.locator('b').first().innerText()).includes('· '+state+' ·')) return;
      }
      throw Error('Expected '+state+': '+await task.innerText());
    };
    await page.fill('#panel [name=brief]','Check the corrected pair');
    await page.fill('#panel [name=criteria]','Report findings');
    await page.click('#panel form button');
    await act('Start');
    let timer;
    try { await Promise.race([started,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('Worker did not start')),10000);})]); }
    finally { clearTimeout(timer); }
    await act('Stop');
    await settle('interrupted');
    assert.equal(await task.getByText('Approve',{exact:true}).count(),0);
    await act('Resume');
    await settle('review');
    await capture(page,'board-review-gate');
    await task.locator('[name=rationale]').fill('Checked worker evidence');
    await act('Approve');
    await settle('accepted');
    await capture(page,'board-accepted');
    await page.reload();
    await openTask();
    await task.locator('b').filter({hasText:/· accepted ·/}).waitFor();
    assert((await task.textContent()).includes('Checked worker evidence'));
    await page.click('#close');
    assert.equal(read('operator.txt'),'concurrent change\n');
    assert.deepEqual(fs.readFileSync(file('.git/index')),index);
    // About names the folder the session runs in and the build.
    await page.click('#settings');
    await page.click('#about');
    await page.waitForSelector('#panel .about-rows');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'about.png')});
    const aboutText=await page.locator('#panel').innerText();
    assert(aboutText.includes(fs.realpathSync(repo)) || aboutText.includes(repo),'about names the folder: '+aboutText);
    assert(/\bMIT\b/.test(aboutText),'about names the license');
    assert.equal(await page.locator('#panel .about-link').count(),3);
    assert.equal(await page.getAttribute('#about','aria-current'),'page');
    await page.click('#close');
    await setup('deny');
    assert.equal(await page.getAttribute('#settings','data-policy'),'allow-explicit');
    await page.click('#new-session');
    await page.waitForSelector('#settings[data-policy="deny"]');
    await page.close();
  } finally {
    if(web) web.kill();
    srv.close();
    fs.rmSync(home,{recursive:true,force:true});
  }
}


// A brand-new install: no key anywhere. The first screen has to say the
// one thing to do, and must not offer four starter prompts that cannot
// run — that was the old first run, a composer that silently did nothing.
// DSH-015: the composer's `@` picker offers project files and recent chats,
// inserts an explicit reference, and a reference the host cannot resolve is
// refused beside the composer instead of being sent as a guess.
async function runMentionSmoke(browser){
  const capture=async(page,name)=>{if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,name+'.png')});};
  const home=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-mention-web-'));
  const repo=path.join(home,'repo');
  fs.mkdirSync(path.join(repo,'src'),{recursive:true});
  fs.writeFileSync(path.join(repo,'notes.txt'),'hello notes\n');
  fs.writeFileSync(path.join(repo,'src','lib.rs'),'fn main() {}\n');
  // A spaced directory, as a docs tree or a screenshot folder has: the
  // bare mention token stops at the gap, so the picker has to insert the
  // quoted spelling and the submit has to accept exactly that text.
  fs.mkdirSync(path.join(repo,'docs dir'),{recursive:true});
  fs.writeFileSync(path.join(repo,'docs dir','guide.md'),'quoted mentions work\n');
  const env={...process.env,HOME:home,WISP_NO_OPEN:'1',WISP_CREDENTIALS_FILE:path.join(home,'credentials.env'),
    WISP_CONFIG_FILE:path.join(home,'config'),WISP_PROJECT_CONFIG_FILE:path.join(home,'project-config'),
    WISP_WEB_STATE_DIR:path.join(home,'web-state'),GIT_CONFIG_NOSYSTEM:'1'};
  // Two chats, seeded through the same binary: the picker offers the one
  // that is not being written in.
  for(const key of ['.wisp-chat','.wisp-chat-2']){
    execFileSync(wispBin,['exec','--demo','--session-root',path.join(repo,key),'--','seed this chat'],{cwd:repo,env});
  }
  let web;
  try {
    web=spawn(wispBin,['web',repo,'--port','0','--demo'],{env,cwd:repo,stdio:['ignore','pipe','inherit']});
    const [line]=await once(web.stdout,'data');
    const page=await browser.newPage({viewport:{width:1280,height:900}});
    const errors=[];
    page.on('pageerror',e=>errors.push(e.message));
    await page.goto(line.toString().match(/http:\/\/\S+/)[0]);
    // The workspace has to be the one with the chats on disk, so let the
    // picker answer for the project the page selected.
    await page.waitForSelector('#prompt:enabled');

    // 1. Both sources are offered, named by kind.
    await page.click('#prompt');
    await page.type('#prompt','@');
    await page.waitForSelector('#mentions');
    await page.waitForSelector('#mentions .mention-group:has-text("Files")');
    await page.waitForSelector('#mentions .mention-group:has-text("Chats")');
    await page.waitForSelector('#mentions .mention-option:has-text("@notes.txt")');
    await page.waitForSelector('#mentions .mention-option:has-text("@.wisp-chat-2")');
    await capture(page,'mentions-open');

    // 2. Typing narrows it, and picking inserts an explicit reference.
    await page.type('#prompt','not');
    // The list is fetched while typing, so wait for the narrowed answer
    // rather than for the previous one to disappear.
    await page.waitForFunction(()=>document.querySelectorAll('#mentions .mention-option').length===1);
    assert.equal(await page.locator('#mentions .mention-option:has-text("@notes.txt")').count(),1,'one file matches "not"');
    assert.equal(await page.locator('#mentions .mention-group').count(),1,'a filtered list names only the source it found');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#mentions',{state:'detached'});
    assert.equal(await page.inputValue('#prompt'),'@notes.txt ','picking inserts the reference and a separator');
    await capture(page,'mentions-picked');

    // 3. Submitting resolves it: the demo echo carries the fenced block,
    // so the transcript shows the reference having become content.
    await page.type('#prompt','summarize');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#events :has-text("demo: echo")',{timeout:20000});
    await page.waitForSelector('#events :has-text("@notes.txt summarize")');
    await capture(page,'mentions-resolved');

    // 3b. A spaced path is offered and its picked text submits: the
    // insert is the grammar's own quoted spelling, not the display path.
    await page.fill('#prompt','');
    await page.type('#prompt','@docs');
    await page.waitForSelector('#mentions .mention-option:has-text("@docs dir/guide.md")');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#mentions',{state:'detached'});
    assert.equal(await page.inputValue('#prompt'),'@"docs dir/guide.md" ','the spaced pick inserts the quoted form');
    await capture(page,'mentions-spaced-picked');
    await page.type('#prompt','summarize');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#events :has-text("quoted mentions work")',{timeout:20000});
    await page.waitForFunction(()=>document.querySelector('#composer')?.dataset.state!=='running');
    await capture(page,'mentions-spaced-resolved');

    // 4. A reference the host cannot resolve is refused with its own name,
    // and the prompt is kept: nothing was sent, so nothing is lost.
    // Wait for the previous run to leave the composer first: Enter during
    // a live run is a stop request, not a new prompt.
    await page.waitForFunction(()=>document.querySelector('#composer')?.dataset.state!=='running');
    await page.fill('#prompt','recap @missing.txt');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#status:has-text("@missing.txt: cannot read file")');
    assert.equal(await page.inputValue('#prompt'),'recap @missing.txt','a refused reference keeps the prompt');
    await capture(page,'mentions-refused');
    assert.deepEqual(errors,[]);
  } finally {
    if(web){web.kill('SIGKILL');await once(web,'exit').catch(()=>{});}
    fs.rmSync(home,{recursive:true,force:true});
  }
}

async function runFirstRunSmoke(browser){
  const home=fs.mkdtempSync(path.join(os.tmpdir(),'wisp-firstrun-'));
  const proj=path.join(home,'proj');
  fs.mkdirSync(proj);
  const creds=path.join(home,'credentials.env');
  fs.writeFileSync(creds,'',{mode:0o600});
  const env={...process.env,HOME:home,WISP_NO_OPEN:'1',WISP_CONFIG_FILE:path.join(home,'config'),
    WISP_PROJECT_CONFIG_FILE:path.join(home,'project-config'),WISP_CREDENTIALS_FILE:creds,
    WISP_WEB_STATE_DIR:path.join(home,'web-state')};
  const srv=spawn(wispBin,['web',proj,'--port','0'],{env,stdio:['ignore','pipe','inherit']});
  try {
    const [line]=await once(srv.stdout,'data');
    const page=await browser.newPage({viewport:{width:1440,height:900}});
    page.setDefaultTimeout(15000);
    await page.goto(line.toString().match(/http:\/\/\S+/)[0]);
    await page.waitForSelector('#first-run:not([hidden])');
    const card=await page.locator('#first-run').innerText();
    assert.match(card,/Connect a provider to start/);
    assert.match(card,/leaves this machine/);
    assert.match(card,/credentials\.env/);
    // One voice, not two: the pill stays out of the card's way.
    assert.equal(await page.locator('#welcome-pill').isVisible(),false);
    // And no starter prompts that would fail on send.
    assert.equal(await page.locator('#suggestions').isVisible(),false);
    await page.locator('#first-run button:has-text("Choose a provider")').click();
    await page.waitForSelector('#panel .provider-title');
    await page.click('#close');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'first-run.png')});
    await page.close();
  } finally { srv.kill(); fs.rmSync(home,{recursive:true,force:true}); }
}

async function main(){
  const [line]=await once(server.stdout,'data');
  const [origin,token]=line.toString().match(/http:\/\/\S+/)[0].split('/#');
  const headers={'X-Wisp-Token':token};
  const route='/api/v0/prompt?project=.&key=new&session=new';
  assert.equal((await fetch(origin+'/api/v0/workspace')).status,403);
  assert.equal((await fetch(origin+route,{method:'POST',headers,body:'forbidden'})).status,403);
  assert.equal((await fetch(origin+route,{method:'POST',headers:{...headers,Origin:origin},body:'/command'})).status,400);
  const browser=await chromium.launch({executablePath:process.env.CHROMIUM || 'chromium',headless:true});
  try {
    const page=await browser.newPage({viewport:{width:1440,height:900}});
    page.setDefaultTimeout(15000);
    const errors=[];
    page.on('pageerror',e=>errors.push(e.message));
    const screenshot=async name=>{if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,name+'.png')});};
    const click=sel=>page.locator(sel).click();
    await page.goto(origin+'/#'+token);
    await page.waitForSelector('#prompt:enabled');
    assert.equal(page.url(),origin+'/');
    await page.waitForSelector('#welcome-pill:visible');
    assert.equal(await page.locator('.setup-options').count(),0);
    assert.equal(await page.getByRole('textbox',{name:'Message Wisp'}).getAttribute('placeholder'),null);
    const artBg=await page.evaluate(()=>getComputedStyle(document.getElementById('art')).backgroundImage);
    assert(artBg && artBg!=='none',`expected #art background image, got ${artBg}`);
    await assertViewportGeometry(page,'desktop-1440-welcome');
    assert.equal(await page.locator('#rail #extensions, #rail #journal, #rail #context').count(),0);
    await page.waitForSelector('#settings.rail-profile .profile-avatar');
    const bottomLeftRadii=await page.evaluate(()=>{
      const btn=document.getElementById('settings');
      const av=btn?.querySelector('.profile-avatar');
      return {
        btn:btn?getComputedStyle(btn).borderRadius:null,
        av:av?getComputedStyle(av).borderRadius:null
      };
    });
    assert.deepEqual(bottomLeftRadii,{btn:'0px',av:'0px'},`bottom-left profile should not be rounded: ${JSON.stringify(bottomLeftRadii)}`);
    await screenshot('welcome');
    assert(await page.locator('body.prism').count());
    assert.deepEqual(await page.locator('.composer-bar button:visible').evaluateAll(nodes=>nodes.map(n=>n.id)),['more','model','send']);
    for(const theme of ['quiet','sunset','dusk','prism']){
      await click('#choose-art');
      await click('.art-options [data-theme="'+theme+'"]');
      await page.waitForSelector('body.'+theme+' #choose-art');
      await page.reload();
      await page.waitForSelector('body.'+theme+' #prompt:enabled');
      await page.waitForSelector('#settings[data-policy="allow-explicit"]');
      assert.equal(await page.locator('#art').isVisible(),theme!=='quiet');
      if(theme!=='quiet'){
        const asset='/signal.svg';
        assert.equal(await page.getAttribute('#hub .wisp-mark','src'),'/signal.svg');
        assert(await page.locator('#art').evaluate(async (art,url)=>{
          const img=new Image();
          img.src=url;
          await img.decode();
          return img.naturalWidth>=1024 && getComputedStyle(art).backgroundImage.includes(url);
        },asset));
        await screenshot(theme);
      }
    }
    await click('#more');
    await page.keyboard.press('ArrowDown');
    assert(await page.locator('#open-settings:focus').count());
    await page.keyboard.press('Escape');
    assert(await page.locator('#more:focus').count());
    await click('#more');
    const chooser=page.waitForEvent('filechooser');
    await click('#attach');
    await (await chooser).setFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample contents')});
    await page.waitForFunction(()=>document.querySelector('#prompt').value.includes('sample contents'));
    await page.fill('#prompt','');

    // Switchable user profiles with per-profile settings (artwork + policy)
    await click('#settings');
    await page.waitForSelector('#panel .profile-card:has-text("Default")');
    await page.waitForSelector('#panel .profile-card:has-text("Reviewer")');
    await page.locator('#panel .profile-card:has-text("Reviewer") button:has-text("Switch")').click();
    await page.waitForSelector('#profile-title:has-text("Reviewer")');
    await page.waitForSelector('#settings[data-policy="ask"]');
    assert(await page.evaluate(()=>document.body.classList.contains('quiet')),'expected quiet theme for Reviewer profile');
    await screenshot('profiles');
    await page.locator('#panel .profile-card:has-text("Default") button:has-text("Switch")').click();
    await page.waitForSelector('#profile-title:has-text("Default")');
    await page.waitForSelector('#settings[data-policy="allow-explicit"]');
    await click('#close');

    // Model picker truthful demo posture & ChatGPT/Gemini/Claude presence
    await click('#model');
    await page.waitForSelector('#panel-title:has-text("Models · ChatGPT, Gemini, Claude & Providers")');
    await page.waitForSelector('#panel .provider-title:has-text("OpenAI")');
    await page.waitForSelector('#panel .provider-title:has-text("Gemini")');
    await page.waitForSelector('#panel .provider-title:has-text("Anthropic (Claude)")');
    await page.locator('#panel button.model-chip').first().click();
    await page.waitForSelector('#panel:has-text("Demo mode (--demo) runs local echo only")');
    await screenshot('model-picker');
    await click('#close');

    await click('#new-session');
    assert.deepEqual(fs.readdirSync(root),[]);
    const prompt='Explain this\n```js\nconst example = "<img src=x>";\n```\nDone';
    await page.fill('#prompt',prompt);
    await page.press('#prompt','Enter');
    await page.waitForSelector('.assistant figure');
    await page.waitForSelector('#send[aria-label="Send message"]');
    await page.waitForSelector('#composer[data-state="completed"]');
    assert.equal(await page.locator('article.user').textContent(),prompt);
    assert.equal(await page.locator('article img').count(),0);
    // Demo echo supplies a real parent turn. Queue only; never start a worker.
    await click('#settings');
    await click('#board');
    const form=page.locator('#panel form');
    assert.equal(await form.locator('[name=turn]').inputValue(),await page.locator('article.user').getAttribute('data-seq'));
    await form.locator('[name=brief]').fill('Inspect demo output');
    await form.locator('[name=criteria]').fill('Report the result');
    await form.locator('[name=gate]').selectOption('none');
    await form.getByText('Create task',{exact:true}).click();
    const task=page.locator('#panel .board-task').filter({hasText:'Inspect demo output'});
    await task.getByText('Start',{exact:true}).waitFor({timeout:5000});
    await click('#close');
    await click('#settings');
    await click('#board');
    await task.waitFor({timeout:5000});
    assert.match(await task.innerText(),/queued.*Inspect demo output[\s\S]*Gate: none[\s\S]*Report the result/);
    await click('#close');
    await assertViewportGeometry(page,'desktop-1440-chat');
    const rowRadii=await page.evaluate(()=>Array.from(document.querySelectorAll('#projects .row.active, #sessions .row.active')).map(el=>({tl:getComputedStyle(el).borderTopLeftRadius,bl:getComputedStyle(el).borderBottomLeftRadius,tr:getComputedStyle(el).borderTopRightRadius,br:getComputedStyle(el).borderBottomRightRadius})));
    assert(rowRadii.length>=1,`expected at least one active rail row, got ${JSON.stringify(rowRadii)}`);
    for(const r of rowRadii){
      assert(r.tl==='0px' && r.bl==='0px' && r.tr==='0px' && r.br==='0px',`active rail rows must be non-rounded, got ${JSON.stringify(r)}`);
    }
    const widthCheck=await page.evaluate(()=>({
      stage:document.getElementById('stage').getBoundingClientRect().width,
      dock:document.getElementById('dock').getBoundingClientRect().width,
      events:document.getElementById('events').getBoundingClientRect().width,
      userRadii:getComputedStyle(document.querySelector('article.user')).borderRadius,
      asstRadii:getComputedStyle(document.querySelector('article.assistant')).borderRadius
    }));
    assert(widthCheck.dock>=widthCheck.stage-2 && widthCheck.events>=widthCheck.stage-2,`chat should use full width, got ${JSON.stringify(widthCheck)}`);
    assert.equal(widthCheck.userRadii,'0px');
    assert.equal(widthCheck.asstRadii,'0px');
    await page.setViewportSize({width:1920,height:900});
    for(const selector of ['article.user','#composer']){
      assert(await page.locator(selector).first().evaluate(el=>el.offsetWidth>=document.querySelector('#stage').clientWidth-80),selector);
    }
    assert(await page.evaluate(()=>{
      const rect=selector=>document.querySelector(selector).getBoundingClientRect();
      const stage=rect('#stage'), composer=rect('#composer'), message=rect('article.user');
      return composer.width===stage.width && composer.bottom===stage.bottom &&
        message.left-stage.left<=12 && message.right<=rect('#timeline').left;
    }),'Chat should fill the dock and keep messages clear of the timeline');
    await page.locator('#composer').click({position:{x:3,y:3}});
    assert(await page.locator('#prompt').evaluate(el=>el===document.activeElement));
    await screenshot('chat');
    await page.setViewportSize({width:1440,height:900});
    await page.fill('#prompt','keep this draft across the hub');
    await click('#hub');
    await page.waitForSelector('dialog.hub[open]');
    await page.waitForSelector('.hub-lists section button:has-text("Explain this")');
    await screenshot('hub');
    assert(await page.locator('dialog.hub').evaluate(el=>el.offsetHeight<550),'short hub should fit content');
    await click('.hub-banner button');
    assert.equal(await page.inputValue('#prompt'),'keep this draft across the hub');
    assert(await page.locator('#prompt').evaluate(el=>el===document.activeElement));
    await click('#hub');
    await click('.hub-shortcuts button:has-text("Settings")');
    await page.waitForSelector('dialog:not(.hub) .profile-card');
    await click('#close');
    await click('#hub');
    await click('.hub-shortcuts button:has-text("Search chats")');
    await page.waitForSelector('dialog:not(.hub) input[type=search]');
    await page.keyboard.press('Escape');
    await page.waitForSelector('dialog[open]',{state:'hidden'});

    // Side-by-side #canvas preview + Raw/Formatted toggle + prompt draft preservation
    await page.fill('#prompt','keep this draft across canvas');
    await page.locator('article.assistant .turn-actions button:has-text("Preview")').first().click();
    await page.waitForSelector('#canvas:visible');
    assert.equal(await page.locator('#canvas-mode').textContent(),'Raw');
    await page.locator('#canvas-mode').click();
    assert.equal(await page.locator('#canvas-mode').textContent(),'Formatted');
    await screenshot('canvas');
    await page.locator('#canvas-close').click();
    await page.waitForSelector('#canvas[hidden]',{state:'attached'});
    assert.equal(await page.inputValue('#prompt'),'keep this draft across canvas');
    await page.fill('#prompt','');

    // Edit in draft populates prompt without mutating session events
    await page.locator('#events button:has-text("Edit in draft")').first().click();
    assert.equal(await page.inputValue('#prompt'),prompt);
    await page.fill('#prompt','');

    // Jump-to-bottom button visibility check at laptop viewport (1280x800)
    await page.setViewportSize({width:1280,height:800});
    await assertViewportGeometry(page,'desktop-1280-chat');
    await page.evaluate(()=>{const sc=document.getElementById('events');if(sc) sc.scrollTop=0;});
    await page.setViewportSize({width:1440,height:900});
    const query='?project=.&key=.wisp-chat&session=chat';
    const replay=async cursor=>(await fetch(origin+'/api/v0/events'+query+cursor,{headers})).json();
    assert.equal((await replay('')).events.length,5);
    assert.equal((await replay('&after=5')).events.length,0);
    assert.equal((await fetch(origin+'/api/v0/stop'+query+'&run=99',{method:'POST',headers:{...headers,Origin:origin},body:''})).status,409);

    // WEB-004: polling preserves unsent text and focus.
    await page.focus('#prompt');
    await page.fill('#prompt','unsent across poll');
    await page.waitForTimeout(2600);
    assert.equal(await page.inputValue('#prompt'),'unsent across poll');
    assert.equal(await page.evaluate(()=>document.activeElement===document.getElementById('prompt')),true);

    // WEB-018: extension panels & status strip render deterministically without XSS.
    await click('#more');
    await page.waitForSelector('#contrib-strip .pill.ok:has-text("Lint: OK")');
    await page.waitForSelector('#more-menu:visible');
    if(process.env.WISP_SCREENSHOTS) await page.screenshot({path:path.join(process.env.WISP_SCREENSHOTS,'more-menu.png')});
    await click('#open-settings');
    await click('#extensions');
    await page.waitForSelector('#panel .pill.ok:has-text("Available")');
    await page.waitForSelector('#panel .pill.off:has-text("Unavailable")');
    assert.equal(await page.evaluate(()=>window.__wispXss),undefined);
    assert.equal(await page.locator('script').count(),1);
    await click('#close');

    // WEB-015: save excerpt durably, remember fact, inspect instructions & source file.
    fs.writeFileSync(path.join(root,'AGENTS.md'),'Stay offline and concise\n');
    fs.writeFileSync(path.join(root,'readme.txt'),'Source preview text\n');
    await page.locator('article.assistant button:has-text("Save excerpt")').first().click();
    await page.waitForSelector('article.assistant button:has-text("Saved to project")');
    await click('#more');
    await click('#open-settings');
    await click('#context');
    await page.waitForSelector('#context[aria-current=page]');
    await page.waitForSelector('#panel h3:has-text("Saved summaries & excerpts")');
    await page.waitForSelector('#panel summary:has-text("AGENTS.md")');
    assert(await page.locator('dialog.settings-page').evaluate(el=>el.offsetWidth===innerWidth && el.offsetHeight===innerHeight));
    await screenshot('settings-context');
    await page.fill('#panel input[placeholder*="Remember"]','Durable smoke fact');
    await page.locator('#panel button:has-text("Remember")').click();
    await page.waitForSelector('#panel p:has-text("Durable smoke fact")');
    await page.locator('#panel button:has-text("readme.txt")').click();
    await page.waitForSelector('#panel pre:has-text("Source preview text")');
    await click('#close');

    // WEB-016: branch from turn without mutating source, and search across journals.
    const beforeBranch=await replay('');
    await page.locator('article.assistant button:has-text("Branch here")').first().click();
    await page.waitForSelector('#status:has-text("Branched through")');
    assert.equal((await replay('')).events.length,beforeBranch.events.length);
    await page.locator('#sessions .row:has-text("Explain this") button').first().click();
    await page.waitForSelector('article.user');
    await click('#search-all');
    await page.fill('#panel input[type="search"]','Explain this');
    await page.locator('#panel button:has-text("Search")').click();
    await page.waitForSelector('#panel button:has-text("Open in conversation")');
    await page.locator('#panel button:has-text("Open in conversation")').first().click();
    await page.waitForSelector('article.hit');

    await page.fill('#prompt','first draft');
    await click('#new-session');
    assert.equal(await page.inputValue('#prompt'),'');
    await page.fill('#prompt','second draft');
    await page.goBack();
    await page.waitForSelector('article.user');
    assert.equal(await page.inputValue('#prompt'),'first draft');
    await page.goForward();
    await page.waitForSelector('.empty');
    assert.equal(await page.inputValue('#prompt'),'second draft');
    await page.reload();
    await page.waitForSelector('#prompt:enabled');
    assert.equal(await page.inputValue('#prompt'),'second draft');
    await page.setViewportSize({width:390,height:844});
    await page.fill('#prompt','');
    await assertViewportGeometry(page,'mobile-390-empty');
    await screenshot('mobile');
    await click('#more');
    await assertViewportGeometry(page,'mobile-menu');
    assert(await page.locator('#more-menu').evaluate(el=>el.getBoundingClientRect().top>=0));
    await page.keyboard.press('Escape');
    await click('#menu');
    await page.locator('#sessions .row:has-text("Explain this") button').first().click();
    await page.waitForSelector('article.user');
    assert(await page.locator('nav').isHidden());
    await assertViewportGeometry(page,'mobile-390-chat');
    assert.equal(await page.locator('.workspace-context').count(),0);
    await click('#more');
    await click('#open-settings');
    await click('#context');
    await page.waitForSelector('#panel:has-text("Runtime & trust")');
    assert(await page.locator('#panel').evaluate(el=>el.scrollWidth<=el.clientWidth));
    await screenshot('mobile-settings');
    await click('#close');
    await screenshot('mobile-chat');
    await click('#menu');
    await click('#hub');
    await page.waitForSelector('dialog.hub[open]');
    assert(await page.locator('#panel').evaluate(el=>el.scrollWidth<=el.clientWidth));
    await screenshot('mobile-hub');
    await page.locator('.hub-lists button:has-text("Explain this")').first().click();
    await page.waitForSelector('article.user');
    assert(await page.locator('nav').isHidden());
    assert.equal(await page.inputValue('#prompt'),'first draft');
    await page.context().setOffline(true);
    await page.waitForSelector('#retry:visible');
    await page.context().setOffline(false);
    await click('#retry');
    await page.waitForSelector('#retry[hidden]',{state:'attached'});
    assert.equal(await page.inputValue('#prompt'),'first draft');
    await page.press('#prompt','Control+Enter');
    await page.waitForSelector('article.assistant:has-text("first draft")');
    await page.waitForSelector('#composer[data-state="completed"]');
    assert.equal((await replay('&after=5')).events.length,5);
    for(let i=1;i<=3;i++){
      await page.fill('#prompt','Waypoint '+i+'\n'+'Example line\n'.repeat(6));
      await page.waitForSelector('#send:enabled[aria-label="Send message"]');
      await page.press('#prompt','Enter');
      await page.waitForSelector('article.assistant:has-text("Waypoint '+i+'")');
      await page.waitForSelector('#composer[data-state="completed"]');
    }
    await page.waitForSelector('#timeline button:nth-child(5)[aria-current][data-state="completed"]');
    assert.equal(await page.locator('#timeline button').count(),await page.locator('article.user').count());
    assert.deepEqual(await page.locator('#timeline .timeline-index').allTextContents(),['1','2','3','4','5']);
    const firstMarkerLabel=await page.locator('#timeline button:first-child').getAttribute('aria-label');
    assert.match(firstMarkerLabel,/^You #1 · .* · Explain this/);
    assert.deepEqual(await page.locator('.turn-meta .prompt-number').allTextContents(),['#1','#2','#3','#4','#5']);
    await page.hover('#timeline button:nth-child(3)');
    await page.waitForSelector('#prompt-preview:has-text("Waypoint 1")');
    await page.mouse.move(10,200);
    assert(await page.evaluate(()=>document.querySelector('#menu').getBoundingClientRect().bottom<=document.querySelector('#scroll').getBoundingClientRect().top));
    await screenshot('mobile-timeline');
    await click('#timeline button:first-child');
    await page.waitForSelector('dialog.settings-page[open]');
    await page.waitForSelector('#panel-title:has-text("Activity")');
    await page.waitForSelector('.turn-trace-header:has-text("You #1")');
    await click('#close');
    await page.waitForSelector('#jump-bottom:visible');
    await page.waitForResponse(r=>r.url().includes('/api/v0/events?'));
    await page.locator('#timeline button:first-child').focus();
    await page.keyboard.press('ArrowDown');
    await page.waitForSelector('#prompt-preview:has-text("first draft")');
    await page.keyboard.press('Enter');
    await page.waitForSelector('dialog.settings-page[open]');
    await click('#close');
    await page.waitForSelector('#timeline button:nth-child(2)[aria-current]');
    await page.setViewportSize({width:1440,height:900});
    await screenshot('timeline');
    await click('#jump-bottom');
    await page.waitForSelector('#timeline button:last-child[aria-current]');
    await page.setViewportSize({width:390,height:844});
    await click('#menu');
    await click('#add');
    await page.fill('#panel input','Sample');
    await click('#panel button');
    await page.waitForSelector('#subtitle:text("Sample")',{state:'attached'});
    assert(fs.existsSync(path.join(root,'Sample','.wisp-chat')));

    // WEB-019: project color + settings persist across page reload.
    await click('#menu');
    await page.locator('#projects .row:has-text("Sample") button[aria-label^="Manage"]').click();
    await page.locator('#panel button:has-text("Teal")').click();
    await click('#menu');
    await page.waitForSelector('#projects .row:has-text("Sample") .dot');
    await page.reload();
    await page.waitForSelector('#prompt:enabled');
    await click('#menu');
    await page.waitForSelector('#projects .row:has-text("Sample") .dot');

    assert.deepEqual(errors,[]);
    await runFirstRunSmoke(browser);
    await runApprovalSmoke(browser);
    await runCodingSmoke(browser);
    await runMentionSmoke(browser);
    await runMultiProviderGeminiSmoke(browser);
    await runSubqAndPiBridgeSmoke(browser);
    console.log('Wisp browser smoke passed');
  } finally {await browser.close();}
}
main().catch(error=>{console.error(error);process.exitCode=1;}).finally(()=>{
  server.kill();
  fs.rmSync(root,{recursive:true,force:true});
  fs.rmSync(stateRoot,{recursive:true,force:true});
});
