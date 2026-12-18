import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import http from 'node:http';
import { gunzipSync, zstdDecompressSync } from 'node:zlib';
import {execFileSync} from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
const require = createRequire(import.meta.url);
const {Statsig, StatsigUser} = require('../../statsig-node/build/index.js');
const fixture = readFileSync(new URL('../../statsig-rust/tests/data/eval_proj_dcs.json',import.meta.url));
const user = (id) => StatsigUser.withUserID(id);

async function setup(adapter, extra={}, specs=fixture) {
  const requests=[];let httpFailure=false;let blockedHttp=null;let releaseHttp=null;
  const server=http.createServer(async(req,res)=>{
    if(req.url.includes('download_config_specs')) { requests.push({path:req.url});res.end(specs);return; }
    const chunks=[];for await(const chunk of req)chunks.push(chunk);
    let body=Buffer.concat(chunks);if(req.headers['content-encoding']==='gzip')body=gunzipSync(body);
    if(req.headers['content-encoding']==='zstd')body=zstdDecompressSync(body);
    requests.push({path:req.url,body:JSON.parse(body.toString()||'{}')});if(blockedHttp)await blockedHttp;res.statusCode=httpFailure?503:200;res.end('{"success":true}');
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const base=`http://127.0.0.1:${server.address().port}`;
  process.env.STATSIG_SDK_EXCEPTION_URL=base+'/v1/sdk_exception';
  const sdk=new Statsig('secret-synthetic-byo',{specsUrl:base+'/v2/download_config_specs',logEventUrl:base+'/v1/log_event',
    outputLogLevel:'none',...(adapter?{exposureAdapter:adapter}:{}),...extra});
  await sdk.initialize();
  return {sdk,requests,setHttpFailure(value){httpFailure=value;},setHttpBlocked(value){if(value){blockedHttp=new Promise(r=>releaseHttp=r);}else{releaseHttp?.();blockedHttp=null;releaseHttp=null;}},async close(){await sdk.shutdown(100);server.closeAllConnections();await new Promise(r=>server.close(r));}};
}

test('default HTTP unchanged; BYO captures assignment identity/time, preserves dedupe and suppression',async()=>{
  const baseline=await setup();
  baseline.sdk.getExperiment(user('user-d'),'test_experiment_no_targeting');await baseline.sdk.flushEvents();
  assert(baseline.requests.flatMap(r=>r.body?.events??[]).some(e=>e.eventName==='statsig::config_exposure'));
  await baseline.close();
  const records=[];const x=await setup({send:async batch=>{records.push(...batch);return {accepted:true};}});
  const a=user('user-d');a.privateAttributes={private:'do-not-leak'};a.custom={custom:'do-not-leak'};
  const before=Date.now();x.sdk.getExperiment(a,'test_experiment_no_targeting');a.userID='switched-B';
  x.sdk.getExperiment(user('user-d'),'test_experiment_no_targeting');
  x.sdk.logEvent(user('user-d'),'purchase');
  x.sdk.getExperiment(user('suppressed'),'test_experiment_no_targeting',{disableExposureLogging:true});
  x.sdk.manuallyLogExperimentExposure(user('manual'),'test_experiment_no_targeting');
  await x.sdk.flushEvents();
  assert.equal(records.filter(r=>r.identity.userID==='user-d'&&r.kind==='experiment').length,1);
  assert.equal(records.filter(r=>r.kind==='event'&&r.eventName==='purchase').length,1);
  assert(records.some(r=>r.identity.userID==='manual'));
  assert(!records.some(r=>r.identity.userID==='suppressed'));
  const r=records.find(r=>r.identity.userID==='user-d'&&r.kind==='experiment');assert.equal(r.kind,'experiment');assert(r.groupName);assert.equal(r.idType,'userID');
  assert(r.time>=before&&r.time<=Date.now());assert(!JSON.stringify(records).includes('do-not-leak'));assert(!JSON.stringify(records).includes('secret-synthetic'));
  assert(!x.requests.flatMap(r=>r.body?.events??[]).some(e=>e.eventName==='statsig::config_exposure'));
  await x.close();
});

test('automatic and manual assignments contain the configured group ID, unassigned checks omit it', async () => {
  const records = [];
  const x = await setup({send: async batch => { records.push(...batch); return {accepted: true}; }});
  try {
    const name = 'test_experiment_no_targeting';
    const groups = x.sdk.getExperimentGroups(name).groups;
    x.sdk.getExperiment(user('auto'), name);
    x.sdk.manuallyLogExperimentExposure(user('manual'), name);
    x.sdk.getExperiment(user('missing'), 'missing-experiment');
    await x.sdk.flushExposures();
    for (const id of ['auto', 'manual']) {
      const record = records.find(r => r.identity.userID === id);
      const assigned = groups.find(g => g.groupName === record.groupName);
      assert.ok(assigned);
      assert.equal(record.groupID, assigned.ruleId);
    }
    const missing = records.find(r => r.identity.userID === 'missing');
    assert.ok(missing);
    assert.equal(missing.groupID, undefined);
  } finally { await x.close(); }
});

test('a second HTTP flush covers records admitted after the first request began', async () => {
  const x = await setup();
  const received = () => x.requests.flatMap(r => r.body?.events ?? [])
    .filter(e => ['first', 'second'].includes(e.eventName)).map(e => e.eventName);
  try {
    await x.sdk.flushEvents();
    x.setHttpBlocked(true);
    x.sdk.logEvent(user('flush'), 'first');
    const first = x.sdk.flushDiagnostics(4000);
    const deadline = Date.now() + 2000;
    while (!received().length && Date.now() < deadline) await delay(5);
    assert.deepEqual(received(), ['first']);
    x.sdk.logEvent(user('flush'), 'second');
    const second = x.sdk.flushDiagnostics(4000);
    assert.equal((await x.sdk.flushDiagnostics(30)).isSuccess, false);
    x.setHttpBlocked(false);
    for (const result of await Promise.all([first, second])) assert.equal(result.isSuccess, true);
    assert.deepEqual(received(), ['first', 'second']);
    assert.equal(x.sdk.getDeliveryQueueStats().standard.retainedCount, 0);
  } finally { x.setHttpBlocked(false); await x.close(); }
});

test('layer parameter timing, delegated group and secondary context',async()=>{
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}});
 const layer=x.sdk.getLayer(user('user-d'),'test_layer_in_holdout');
 assert.equal(x.sdk.getExposureDeliveryStats().admitted,0);
 layer.get('exp_val','err');await x.sdk.flushExposures();
 assert.equal(records.length,1);const r=records[0];assert.equal(r.kind,'layer_parameter');assert.equal(r.parameterName,'exp_val');
 assert.equal(r.isExplicitParameter,true);assert(r.allocatedExperiment);assert(r.groupName);assert(r.secondaryExposures.length>0);
 await x.close();
});

test('all standard events use BYO; only SDK-created diagnostics use HTTP during adapter failure',async()=>{
 const batches=[];const x=await setup({apiKey:'synthetic-adapter-credential-do-not-log',send:async b=>{batches.push(b);return {accepted:false};}});
 x.sdk.checkGate(user('exposure'),'test_public');
 for(const name of ['normal','statsig::diagnostics','statsig::gate_exposure'])x.sdk.logEvent(user('custom'),name,7,{typed:true});
 x.sdk.checkGate(user('suppressed'),'test_public',{disableExposureLogging:true});
 x.sdk.forwardLogLineEvent(user('log-user'),'info','captured-line',{context:'synthetic'});
 await x.sdk.flushEvents();
 const events=x.requests.flatMap(r=>r.body?.events??[]);
 assert(events.length>0);assert(events.every(e=>e.eventName==='statsig::diagnostics'&&e.user.userID==null));
 assert(!JSON.stringify(x.requests).includes('synthetic-adapter-credential-do-not-log'));
 assert(!JSON.stringify(batches).includes('synthetic-adapter-credential-do-not-log'));
 const records=[...new Map(batches.flat().map(r=>[r.deliveryId,r])).values()];
 assert.equal(records.length,6);assert(records.some(r=>r.kind==='gate'&&r.identity.userID==='exposure'));
 for(const name of ['normal','statsig::diagnostics','statsig::gate_exposure','statsig::non_exposed_checks','statsig::log_line'])assert(records.some(r=>r.kind==='event'&&r.eventName===name));
 const custom=records.find(r=>r.eventName==='normal');assert.equal(custom.value,7);assert.equal(custom.metadata.typed,true);
 const stats=x.sdk.getDeliveryQueueStats();assert.equal(stats.standard.terminalUnaccepted,6);assert(stats.diagnostics.accepted>=1);assert.equal(stats.http.acceptedStandard,0);
 await x.close();
});

for(const [name,fn] of [
 ['false ack',async()=>({accepted:false})],['throw',()=>{throw Error('synthetic');}],
 ['rejected promise',async()=>{throw Error('synthetic');}],['malformed',async()=>true],['extra keys',async()=>({accepted:true,extra:true})],
 ['extra symbol key', async () => ({accepted:true, [Symbol('extra')]:true})],
]) test(`retries ${name} three times then terminal without fallback`,async()=>{
 const ids=[];const x=await setup({send:b=>{ids.push(b[0].deliveryId);b[0].identity.userID='mutated';return fn();}});
 x.sdk.checkGate(user(name),'test_public');const result=await x.sdk.flushExposures();
 assert.equal(result.terminalUnaccepted,1);assert.equal(ids.length,3);assert.equal(new Set(ids).size,1);
 assert.equal(x.sdk.getExposureDeliveryStats().accepted,0);await x.close();
});

test('malformed acknowledgements warn once across retries', async () => {
 const warnings=[];
 const x=await setup({send:async()=>({accepted:true,receipt:'private-receipt'})},{outputLogLevel:'warn'});
 const original=console.warn;
 try {
  console.warn=(...args)=>warnings.push(args.join(' '));
  x.sdk.checkGate(user('bad-ack'),'test_public');
  assert.equal((await x.sdk.flushExposures()).terminalUnaccepted,1);
  const messages=warnings.filter(message=>message.includes('exposureAdapter.send'));
  assert.equal(messages.length,1);
  assert(!messages[0].includes('private-receipt'));
 } finally { console.warn=original; await x.close(); }
});

test('lost acknowledgement retries stable ID/fresh snapshot, later occurrence new ID',async()=>{
 let count=0;const seen=[];const x=await setup({send:async b=>{seen.push(structuredClone(b));b[0].identity.userID='mutated';if(++count===1)throw Error('lost acknowledgement');return {accepted:true};}});
 x.sdk.checkGate(user('original'),'test_public');await x.sdk.flushExposures();
 assert.equal(seen.length,2);assert.equal(seen[0][0].deliveryId,seen[1][0].deliveryId);assert.equal(seen[1][0].identity.userID,'original');
 x.sdk.checkGate(user('later'),'test_public');await x.sdk.flushExposures();assert.notEqual(seen[2][0].deliveryId,seen[0][0].deliveryId);await x.close();
});

test('slow callback times out without overlapping invocation; late true counted after shutdown',async()=>{
 let resolve;let calls=0;const x=await setup({send:()=>{calls++;return new Promise(r=>resolve=r);}});
 x.sdk.checkGate(user('slow'),'test_public');await delay(1100);
 const result=await x.sdk.flushExposures(20);assert.equal(result.deadlineExpired,true);assert.equal(calls,1);assert.equal(x.sdk.getExposureDeliveryStats().timeouts,1);
 await x.sdk.shutdown(20);resolve({accepted:true});await delay(50);
 const stats=x.sdk.getExposureDeliveryStats();assert.equal(stats.lateAccepted,1);assert.equal(stats.lateCompletions,1);assert.equal(calls,1);await x.close();
});

test('overflow drops newest after semantic cache update; recovery does not undo dedupe',async()=>{
 let resolve;let blocked=true;const x=await setup({send:()=>blocked?new Promise(r=>resolve=r):Promise.resolve({accepted:true})});
 x.sdk.checkGate(user('blocker'),'test_public');await delay(20);
 for(let i=0;i<1100;i++)x.sdk.checkGate(user('overflow-'+i),'test_public');
 let stats=x.sdk.getExposureDeliveryStats();assert.equal(stats.admitted,1000);assert.equal(stats.overflowDrops,101);
 assert.equal((await x.sdk.flushDiagnostics(500)).isSuccess,true);
 const isolated=x.sdk.getDeliveryQueueStats();assert.equal(isolated.standard.pendingCount,1000);assert(isolated.diagnostics.accepted>=1);
 blocked=false;resolve({accepted:true});await x.sdk.flushExposures();
 const before=x.sdk.getExposureDeliveryStats().admitted;x.sdk.checkGate(user('overflow-1099'),'test_public');assert.equal(x.sdk.getExposureDeliveryStats().admitted,before);
 x.sdk.checkGate(user('recovery-new'),'test_public');await x.sdk.flushExposures();assert.equal(x.sdk.getExposureDeliveryStats().accepted,1001);await x.close();
});

test('flush snapshots, concurrent flush and reentrant delivery calls are bounded',async()=>{
 let release;let calls=0;let sdk;let reentrant;
 const x=await setup({send:async()=>{calls++;if(calls===1){reentrant=sdk.flushExposures(10);await new Promise(r=>release=r);}return {accepted:true};}});sdk=x.sdk;
 sdk.checkGate(user('first'),'test_public');await delay(20);
 const first=sdk.flushExposures(1000);const concurrent=sdk.flushExposures(1000);
 for(let i=0;i<20;i++)sdk.checkGate(user('after-'+i),'test_public');release();
 const [a,b,r]=await Promise.all([first,concurrent,reentrant]);assert.equal(a.watermark,1);assert.equal(b.watermark,1);assert.equal(a.accepted,1);assert.equal(b.accepted,1);assert.equal(r.deadlineExpired,true);
 await sdk.flushExposures();await x.close();
});

test('disableAllLogging suppresses admission; disableNetwork permits explicitly configured customer callback',async()=>{
 let calls=0;const x=await setup({send:async()=>{calls++;return {accepted:true};}},{disableAllLogging:true});
 x.sdk.checkGate(user('disabled'),'test_public');await x.sdk.flushExposures();assert.equal(calls,0);await x.close();
 const sdk=new Statsig('secret-synthetic',{disableNetwork:true,outputLogLevel:'none',exposureAdapter:{send:async()=>{calls++;return {accepted:true};}}});
 await sdk.initialize();sdk.checkGate(user('offline'),'missing');await sdk.flushExposures();assert.equal(calls,1);await sdk.shutdown();
});

test('sampling bypass retains all BYO layer occurrences and preserves dedupe',async()=>{
 const sampled=readFileSync(new URL('../../statsig-rust/tests/data/dcs_with_analytical_exposure_sampling.json',import.meta.url));
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}},{},sampled);
 for(let i=0;i<80;i++){const u=user('sampled-'+i);x.sdk.getLayer(u,'json_sampled_layer').get('param','fallback');x.sdk.getLayer(u,'json_sampled_layer').get('param','fallback');}
 await x.sdk.flushExposures();assert.equal(records.length,80);assert.equal(new Set(records.map(r=>r.deliveryId)).size,80);await x.close();
});

test('secondary promotion preserves generated SDK occurrences and nested context',async()=>{
 const specs=JSON.parse(fixture);specs.sdk_configs.sec_expo_number=1000;
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}},{experimentalFlags:['sec_expo_as_primary:byo-poc']},JSON.stringify(specs));
 x.sdk.getLayer(user('user-d'),'test_layer_in_holdout').get('exp_val','err');await x.sdk.flushExposures();
 const parent=records.find(r=>r.kind==='layer_parameter');assert(parent.secondaryExposures.length>0);assert(records.some(r=>r.kind==='secondary'));await x.close();
});

test('malformed acknowledgement getters and cyclic values fail without escaping native boundary',async()=>{
 for(const bad of [()=>Object.assign(Object.create({accepted:true}),{other:true}),()=>Object.defineProperty({other:true},'accepted',{value:true}),()=>Object.defineProperty({},'accepted',{enumerable:true,get(){throw Error('getter');}}),()=>{const result={accepted:true};result.self=result;return result;}]){
  const x=await setup({send:async()=>bad()});x.sdk.checkGate(user('bad-result'),'test_public');await x.sdk.flushExposures();assert.equal(x.sdk.getExposureDeliveryStats().terminalUnaccepted,1);await x.close();
 }
});

test('shutdown seals admission during drain; callback completion does not start another callback',async()=>{
 let resolve;let calls=0;const x=await setup({send:()=>{calls++;return new Promise(r=>resolve=r);}});
 x.sdk.checkGate(user('before-shutdown'),'test_public');await delay(20);const shutdown=x.sdk.shutdown(50);
 for(let i=0;i<10;i++)x.sdk.checkGate(user('after-shutdown-'+i),'test_public');
 resolve({accepted:true});await shutdown;assert.equal(calls,1);assert.equal(x.sdk.getExposureDeliveryStats().admitted,1);assert.equal(x.sdk.getExposureDeliveryStats().overflowDrops,0);await x.close();
});

test('never-settling callback does not pin child process after bounded shutdown',async()=>{
 const modulePath=require.resolve('../../statsig-node/build/index.js');
 const code=`const {Statsig,StatsigUser}=require(${JSON.stringify(modulePath)});(async()=>{const s=new Statsig('secret-child',{disableNetwork:true,outputLogLevel:'none',exposureAdapter:{send:async()=>new Promise(()=>{})}});await s.initialize();s.checkGate(StatsigUser.withUserID('never'),'missing');await new Promise(r=>setTimeout(r,20));await s.shutdown(20);console.log('bounded-shutdown');})()`;
 const output=execFileSync(process.execPath,['-e',code],{timeout:3000,encoding:'utf8'});assert.match(output,/bounded-shutdown/);
});


test('semantic experiment kind remains explicit for missing specs; config API stays config',async()=>{
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}});
 x.sdk.getExperiment(user('missing-experiment'),'missing');
 x.sdk.getDynamicConfig(user('config-api'),'test_experiment_no_targeting');
 await x.sdk.flushExposures();assert.equal(records.find(r=>r.identity.userID==='missing-experiment').kind,'experiment');assert.equal(records.find(r=>r.identity.userID==='config-api').kind,'config');await x.close();
});


test('flush boundary is captured on JS invocation before synchronous later evaluations',async()=>{
 const x=await setup({send:async()=>({accepted:true})});
 for(let rep=0;rep<30;rep++){
  x.sdk.checkGate(user('boundary-before-'+rep),'test_public');const expected=x.sdk.getExposureDeliveryStats().admitted;
  const pending=x.sdk.flushExposures();
  for(let i=0;i<20;i++)x.sdk.checkGate(user('boundary-after-'+rep+'-'+i),'test_public');
  assert.equal((await pending).watermark,expected);
 }
 await x.close();
});

test('byte cap rejects oversized captured identity without invoking adapter',async()=>{
 let calls=0;const x=await setup({send:async()=>{calls++;return {accepted:true};}});
 x.sdk.checkGate(user('oversized-'+ 'x'.repeat(1_048_576)),'test_public');await x.sdk.flushExposures();
 assert.equal(calls,0);assert.equal(x.sdk.getExposureDeliveryStats().overflowDrops,1);assert.equal(x.sdk.getExposureDeliveryStats().admitted,0);await x.close();
});

test('config polling and diagnostic HTTP flush remain independent while standard BYO never settles',async()=>{
 const x=await setup({send:async()=>new Promise(()=>{})},{specsSyncIntervalMs:1000});
 x.sdk.checkGate(user('stalled'),'test_public');x.sdk.logEvent(user('queued-custom'),'standard-during-stall');
 const start=Date.now();assert.equal((await x.sdk.flushDiagnostics(500)).isSuccess,true);assert(Date.now()-start<500);
 await delay(1250);assert.equal((await x.sdk.flushDiagnostics(500)).isSuccess,true);
 assert(x.requests.filter(r=>r.path.includes('download_config_specs')).length>=2);
 const events=x.requests.flatMap(r=>r.body?.events??[]);assert(events.length>=1);assert(events.every(e=>e.eventName==='statsig::diagnostics'));
 const stats=x.sdk.getDeliveryQueueStats();assert.equal(stats.standard.pendingCount,2);assert(stats.diagnostics.accepted>=1);
 await x.sdk.shutdown(20);await x.close();
});

test('default shares one retained budget and combines the two logical queues into bounded HTTP batches',async()=>{
 const x=await setup(null,{eventLoggingMaxQueueSize:10});
 for(let i=0;i<9;i++)x.sdk.logEvent(user('normal'),'combined-'+i);
 await delay(100);await x.sdk.flushEvents();
 const stats=x.sdk.getDeliveryQueueStats();assert.equal(stats.mode,'default');assert(stats.http.combinedBatches>=1);
 assert.equal(stats.shared.retainedCount,0);assert.equal(stats.shared.maxCount,1010);
 assert(x.requests.flatMap(r=>r.body?.events??[]).some(e=>e.eventName==='combined-0'));
 assert(x.requests.flatMap(r=>r.body?.events??[]).some(e=>e.eventName==='statsig::diagnostics'));
 await x.close();
});

test('HTTP diagnostic outage does not block healthy standard adapter and cannot recursively create diagnostics',async()=>{
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}});
 try {
  // Initialize diagnostics are generated by an async OpsStats observer. Await its
  // admission before measuring whether HTTP failures create additional records.
  const deadline=Date.now()+500;
  while(x.sdk.getDeliveryQueueStats().diagnostics.admitted===0&&Date.now()<deadline)await delay(5);
  const before=x.sdk.getDeliveryQueueStats().diagnostics.admitted;assert(before>=1);
  x.setHttpFailure(true);
  const failing=x.sdk.flushDiagnostics(100);x.sdk.logEvent(user('healthy'),'healthy-adapter');
  assert.equal((await x.sdk.flushExposures(500)).deadlineExpired,false);assert(records.some(r=>r.eventName==='healthy-adapter'));
  assert.equal((await failing).isSuccess,false);await delay(50);
  const stats=x.sdk.getDeliveryQueueStats();assert.equal(stats.diagnostics.admitted,before);assert(x.requests.some(r=>r.path.includes('log_event')));assert(stats.diagnostics.retainedCount>=1||stats.http.failures>=1||stats.diagnostics.terminalUnaccepted>=1);
 } finally {x.setHttpFailure(false);await x.close();}
});

test('diagnostic timer delivery continues without an explicit flush during stalled standard delivery',async()=>{
 process.env.STATSIG_TEST_OVERRIDE_TICK_INTERVAL_MS='10';process.env.STATSIG_TEST_OVERRIDE_MIN_FLUSH_INTERVAL_MS='10';process.env.STATSIG_TEST_OVERRIDE_MAX_FLUSH_INTERVAL_MS='20';
 const x=await setup({send:async()=>new Promise(()=>{})});
 try { x.sdk.logEvent(user('stalled'),'pending-standard');await delay(150);
  assert(x.requests.flatMap(r=>r.body?.events??[]).some(e=>e.eventName==='statsig::diagnostics'));
  assert.equal(x.sdk.getDeliveryQueueStats().standard.pendingCount,1);
 } finally {delete process.env.STATSIG_TEST_OVERRIDE_TICK_INTERVAL_MS;delete process.env.STATSIG_TEST_OVERRIDE_MIN_FLUSH_INTERVAL_MS;delete process.env.STATSIG_TEST_OVERRIDE_MAX_FLUSH_INTERVAL_MS;await x.close();}
});

test('HTTP flush waits for a scheduled send that already owns its batch', async () => {
  const overrides = {
    STATSIG_TEST_OVERRIDE_TICK_INTERVAL_MS: '10',
    STATSIG_TEST_OVERRIDE_MIN_FLUSH_INTERVAL_MS: '10',
    STATSIG_TEST_OVERRIDE_MAX_FLUSH_INTERVAL_MS: '20',
  };
  const previous = Object.fromEntries(Object.keys(overrides).map(key => [key, process.env[key]]));
  Object.assign(process.env, overrides);
  let x;
  try {
    x = await setup();
    x.setHttpBlocked(true);
    x.sdk.logEvent(user('scheduled'), 'scheduled');
    const receipts = () => x.requests.flatMap(r => r.body?.events ?? []).filter(e => e.eventName === 'scheduled');
    const deadline = Date.now() + 2000;
    while (!receipts().length && Date.now() < deadline) await delay(5);
    assert.equal(receipts().length, 1);
    assert.equal((await x.sdk.flushDiagnostics(30)).isSuccess, false);
    x.setHttpBlocked(false);
    assert.equal((await x.sdk.flushDiagnostics(2000)).isSuccess, true);
    assert.equal(x.sdk.getDeliveryQueueStats().standard.retainedCount, 0);
    assert.equal(receipts().length, 1);
  } finally {
    if (x) { x.setHttpBlocked(false); await x.close(); }
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

test('disableAllLogging preserves the inherited non-exposed aggregate bypass without admitting ordinary events',async()=>{
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}},{disableAllLogging:true});
 try {
  x.sdk.logEvent(user('disabled'),'ordinary-disabled');x.sdk.checkGate(user('disabled'),'test_public');
  x.sdk.checkGate(user('suppressed'),'test_public',{disableExposureLogging:true});
  await x.sdk.flushExposures();
  assert.equal(records.length,1);assert.equal(records[0].kind,'event');assert.equal(records[0].eventName,'statsig::non_exposed_checks');
  assert.equal(JSON.parse(records[0].metadata.checks).test_public,1);
  assert.equal(x.sdk.getDeliveryQueueStats().diagnostics.admitted,0);
 } finally {await x.close();}
});


test('diagnostic flush deadlines observe one retained HTTP worker; late success releases ownership without duplicates',async()=>{
 const records=[];const x=await setup({send:async b=>{records.push(...b);return {accepted:true};}});
 try {
  const readyBy=Date.now()+500;while(x.sdk.getDeliveryQueueStats().diagnostics.admitted===0&&Date.now()<readyBy)await delay(5);
  assert.equal(x.sdk.getDeliveryQueueStats().diagnostics.admitted,1);x.setHttpBlocked(true);
  const helpers=Array.from({length:20},()=>x.sdk.flushDiagnostics(20));
  x.sdk.logEvent(user('healthy-during-http'),'normal-while-http-pending');
  assert.equal((await x.sdk.flushExposures(200)).deadlineExpired,false);
  const outcomes=await Promise.all(helpers);assert(outcomes.every(r=>r.isSuccess===false));
  const receivedBy=Date.now()+500;while(!x.requests.some(r=>r.path.includes('log_event'))&&Date.now()<receivedBy)await delay(5);
  const pending=x.sdk.getDeliveryQueueStats();assert.equal(pending.diagnostics.retainedCount,1);assert(pending.diagnostics.retainedBytes>0);
  assert.equal(pending.http.attempts,1);assert.equal(pending.diagnostics.accepted,0);assert.equal(pending.diagnostics.terminalUnaccepted,0);
  assert.equal(x.requests.filter(r=>r.path.includes('log_event')).length,1);assert.equal(records.length,1);
  x.setHttpBlocked(false);assert.equal((await x.sdk.flushDiagnostics(500)).isSuccess,true);
  const settled=x.sdk.getDeliveryQueueStats();assert.equal(settled.diagnostics.accepted,1);assert.equal(settled.diagnostics.retainedCount,0);
  assert.equal(settled.http.attempts,1);assert.equal(settled.http.acceptedStandard,0);assert.equal(records.length,1);
 } finally {x.setHttpBlocked(false);await x.close();}
});
