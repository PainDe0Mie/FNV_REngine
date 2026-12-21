// Tests de la simulation pure, sans dépendance npm. Lancer avec Node 18 ou plus récent.
const {readFileSync} = require('node:fs')
const {runInNewContext} = require('node:vm')
const {join} = require('node:path')
const assert = require('node:assert/strict')
const html = readFileSync(join(__dirname,'../src/plugins/report.html'),'utf8')
const match = html.match(/<script id="model">([\s\S]*?)<\/script>/)
assert.ok(match, 'Le modèle doit être disponible hors ligne')
const createModel = runInNewContext(match[1] + '\ncreateModel')
const plugin = (name, parents=[]) => ({
  name, masters: parents.map(plugin=>({plugin,name:String(plugin)})), problem:null
})
const plugins = [plugin('BASE.esm'),plugin('Cité.esm',[0]),plugin('Pluie.esp',[0]),plugin('Soleil.esp',[1,0])]
const version = (source, deleted=false, kind='STAT')=>({source,deleted,kind})
const form = (...versions)=>({origin:0, object:300, versions:versions.sort((a,b)=>a.source-b.source)})
const forms = [
  form(version(0),version(2),version(3,true)),form(version(0),version(3)),
  form(version(0),version(1),version(1)),form(version(0),version(3,false,'NPC_')),form(version(2))
]
const lab=createModel({plugins,forms,order:[0,1,2,3],by_date:[0,2,3,1]})
const start=lab.initial(),ref=lab.resolve(start)
assert.deepEqual([...ref.winners],[3,3,-2,-2,-2])
assert.deepEqual([...ref.stats],[5,1,1,0,3])
assert.equal(ref.pairCounts.get(2*plugins.length+3),1)
assert.equal(ref.live,4)
const before=JSON.stringify(start)
const impact=lab.predict(start,ref,1)
assert.equal(impact.changes,2)
assert.equal(impact.disappear,0)
assert.equal(impact.fixed,2)
assert.equal(impact.uncertain,0)
assert.deepEqual([...impact.lost],[3])
assert.deepEqual([...impact.gained],[])
assert.equal(JSON.stringify(start),before)
assert.deepEqual([...lab.predict(start,ref,0).lost],[1,2,3])
const noCity=lab.clone(start);noCity.enabled[1]=false
const recovery=lab.predict(noCity,lab.resolve(noCity),1)
assert.deepEqual([...recovery.gained],[3])
assert.equal(recovery.uncertain,2)
assert.equal(recovery.fixed,0)
assert.equal(lab.predict(start,ref,0).disappear,2)
const noBase=lab.clone(start);noBase.enabled[0]=false
assert.ok(lab.predict(noBase,lab.resolve(noBase),1).changes===0)
const b=lab.clone(start)
b.order=[0,1,3,2]
const r=lab.resolve(b,ref)
assert.deepEqual([...r.stats],[5,1,0,1,3])
assert.equal(r.winners[0],2)
assert.equal(r.pairCounts.get(3*plugins.length+2),1)
b.enabled[1]=false
const c=lab.resolve(b,ref)
assert.equal(c.winners[1],0)
assert.equal(c.live,2)
assert.equal(c.stats[3],2)
assert.ok(c.issues[3].includes('Cité'))
assert.ok(start.enabled[1])
b.enabled[1]=true
b.order=[3,0,1,2]
assert.ok(lab.resolve(b).issues[3].includes('après'))
const fixed=lab.repair(b)
assert.deepEqual([...fixed.order],[0,1,3,2])
assert.equal(lab.resolve(fixed).live,4)
const loaded=lab.parseText('# Commentaire\nbase.ESM\ncité.ESM\nPluie.ESP\n',false)
assert.deepEqual([...loaded.enabled],[true,true,true,false])
assert.deepEqual([...loaded.order],[0,1,2,3])
assert.deepEqual([...lab.parseText('Pluie.esp\n*Base.esm\n*Cité.esm',false).enabled],[true,true,false,false])
assert.deepEqual([...lab.parseText('Base.esm\nPluie.esp\nCité.esm',true).order],[0,2,1,3])
assert.throws(()=>lab.parseText('Vide.esp',false))
assert.throws(()=>lab.parseText('   \n# Pas de fichier',false))
assert.throws(()=>lab.parseText('Base.esm\nbase.esm',true))
const bundle=lab.save(start,b)
const restored=lab.load(JSON.parse(JSON.stringify(bundle)))
assert.deepEqual([...restored.current.order],b.order)
assert.deepEqual([...restored.baseline.enabled],[...start.enabled])
assert.throws(()=>lab.load({format:'inconnu'}))
assert.throws(()=>lab.load({...bundle,current:{order:['base.esm'],enabled:[]}}))
const few=lab.initial()
few.enabled[0]=false
const down=lab.resolve(few,ref)
assert.equal(down.live,0)
assert.equal(down.stats[3],2)
assert.equal(lab.resolve(lab.repair(few)).live,4)
console.log('Priorités, suppressions, homonymes, dépendances, import et restauration conformes.')

// La comparaison tient compte des noms qui manquent avant de décider si les
// plugins communs ont réellement été intervertis.
const partial=lab.inspectSave(['Base.esm','Inconnu.esp','Cité.esm','Soleil.esp'],start,ref)
assert.deepEqual([...partial.missing],['Inconnu.esp'])
assert.deepEqual([...partial.extra],['Pluie.esp'])
assert.equal(partial.moved.length,0)
assert.equal(partial.match,false)
const inverted=lab.inspectSave(['Base.esm','Pluie.esp','Cité.esm','Soleil.esp'],start,ref)
assert.equal(inverted.moved.length,2)
assert.equal(lab.inspectSave(plugins.map(p=>p.name),start,ref).match,true)
const wanted=lab.clone(start);wanted.enabled[1]=false
assert.deepEqual([...lab.repair(wanted).order],[0,1,2,3])
const inactive=lab.clone(start);inactive.enabled[2]=false
assert.deepEqual([...lab.repair(inactive).order],[0,1,2,3])
const off=lab.inspectSave(plugins.map(p=>p.name),wanted,lab.resolve(wanted))
assert.deepEqual([...off.inactive],['Cité.esm'])
assert.deepEqual([...off.blocked],['Soleil.esp'])

const readSave = runInNewContext(match[1]+'\nreadSave',{TextDecoder})
function sample(list){
  const u32=n=>{const b=Buffer.alloc(4);b.writeUInt32LE(n);return b}
  const field=s=>Buffer.from(String.fromCharCode(s.length,0)+'|'+s+'|','latin1')
  const h=Buffer.alloc(153)
  h.write('FO3SAVEGAME');h.writeUInt32LE(h.length-15,11)
  h.writeUInt32LE(48,15);h.writeUInt32LE(5,85);h.writeUInt32LE(4,90)
  for(const p of [19,84,89,94])h[p]=124
  h.write('NOM_PRIVE',103)
  const table=Buffer.concat([Buffer.from([list.length,124]),...list.map(field)])
  return Buffer.concat([h,Buffer.alloc(60),Buffer.from([27]),u32(table.length),table,Buffer.alloc(100)])
}
async function saves(){
  const expected=['FalloutNV.esm','Cité.esm','Pluie.esp']
  const data=sample(expected)
  const reads=[]
  const file={
    size:data.length,
    slice(a,b){reads.push([a,b]);return new Blob([data.subarray(a,b)])}
  }
  assert.deepEqual([...(await readSave(file))],expected)
  assert.deepEqual(reads,[[0,20],[84,95],[213,218],[218,data.length-100]])
  for(const n of [0,10,19,84,94,215,217,218,data.length-101])
    await assert.rejects(readSave(new Blob([data.subarray(0,n)])))
  for(const list of [[],['Autre.esm'],['FalloutNV.esm','falloutnv.ESM'],['FalloutNV.esm','../A.esp']])
    await assert.rejects(readSave(new Blob([sample(list)])))
  for(const at of [0,11,15,19,84,88,89,93,94,215,218,219,222,236]){
    const altered=Buffer.from(data);altered[at]^=0xff
    await assert.rejects(readSave(new Blob([altered])))
  }
  console.log('Sauvegardes FOS v48, quatre lectures limitées, entrées invalides et écarts de sélection vérifiés.')
}
saves().catch(e=>{console.error(e);process.exitCode=1})
