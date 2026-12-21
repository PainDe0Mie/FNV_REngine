"""Contrôle hors ligne du rapport ESM et ESP. Python 3.10+, Playwright et Chromium."""
from pathlib import Path
import argparse
import itertools
import json
import re
import shutil
import struct
import time
from playwright.sync_api import sync_playwright
from test_plugins import BASE, LAND, CENTRE, LIGHT, PATCH, ROUTE, GARDEN, BROKEN, parse_html


def fake_list(names, version=48):
    # En-tête PC et liste seulement. Le programme de test ne crée aucun fichier de partie.
    def u32(n):
        return struct.pack('<I', n)

    def field(n):
        return u32(n) + b"|"

    def text(s):
        encoded = s.encode("cp1252")
        return struct.pack("<H", len(encoded)) + b"|" + encoded + b"|"

    h = field(version) + bytes(64) + b"|" + field(3) + field(2) + field(5)
    h += text("ChampNonLu") + text("") + field(1) + text("X") + text("001.02.03")
    table = bytes([len(names), 124]) + b"".join(map(text, names))
    return b"FO3SAVEGAME" + u32(len(h)) + h + bytes(18) + b"\x1b" + u32(len(table)) + table + bytes(100)


def verify_model(page, report):
    # Vérification indépendante de 256 sélections et des 120 permutations des cinq ESP valides.
    names = [p['name'] for p in report['plugins']]
    indices = {name: names.index(name) for name in names}
    custom = [indices[k] for k in (CENTRE, LIGHT, ROUTE, GARDEN, PATCH)]
    orders = [[indices[BASE], indices[LAND], *p, indices[BROKEN]] for p in itertools.permutations(custom)]
    cases = [{'order': report['order'], 'enabled': list(p)}
             for p in itertools.product([False, True], repeat=len(names))]
    cases.extend({'order': order, 'enabled': [True] * len(names)} for order in orders)
    out = page.evaluate("""cases=>{
      const model=createModel(data),ref=model.resolve(model.initial())
      return cases.map(s=>{
        const r=model.resolve(s,ref)
        const projected=s.enabled.map((_,i)=>{
          const p=model.predict(s,r,i)
          return [p.changes,p.disappear,p.lost,p.gained]
        })
        return [r.live,r.blocked,[...r.winners],r.stats,projected]
      })
    }""", cases)
    def simulate(state):
        accepted = []
        for i in state['order']:
            p = report['plugins'][i]
            if state['enabled'][i] and not p['problem'] and all(m['plugin'] in accepted for m in p['masters']):
                accepted.append(i)
        expected = []
        concurrent = removed = changes = 0
        for form in report['forms']:
            values = {v['source']: v['deleted'] for v in form['versions']}
            selected = [s for s in accepted if s in values]
            end = selected[-1] if selected else -1
            expected.append(end)
            removed += int(values.get(end, False))
            concurrent += int(len(selected) > 2)
            changes += int(end != [i for i in report['order'] if i in values][-1])
        stats = [len(expected), concurrent, removed, changes, 0]
        return accepted, expected, stats

    for state, actual in zip(cases, out, strict=True):
        accepted, expected, stats = simulate(state)
        assert actual[:4] == [len(accepted), sum(state['enabled'])-len(accepted), expected, stats], (state, actual[:4], stats)
        for i, prediction in enumerate(actual[-1]):
            toggled = state['enabled'].copy()
            toggled[i] = not toggled[i]
            future, after, _ = simulate({'enabled':toggled, 'order':state['order']})
            lost = [j for j in accepted if j != i and j not in future]
            gained = [j for j in future if j != i and j not in accepted]
            changes = sum(x != y for x, y in zip(expected,after,strict=True))
            gone = sum(x >= 0 and y == -1 for x, y in zip(expected,after,strict=True))
            assert prediction == [changes,gone,lost,gained], (state,i,prediction)
    print(len(cases), "sélections et ordres vérifiés sur", len(report['forms']), "objets.")
    print(len(cases)*len(names), "prévisions de retrait et d’activation vérifiées.")


def check(browser, folder, large, pictures):
    errors = []

    def open_report(path):
        p = browser.new_page(offline=True, locale="fr-FR", viewport={"width":1440, "height":970},
                             accept_downloads=True)
        p.set_default_timeout(10000)
        p.on('pageerror', lambda error: errors.append(str(error)))
        p.on('console', lambda m: errors.append(m.text) if m.type=='error' else None)
        p.on('request', lambda request: errors.append(request.url) if request.url.startswith(('http:', 'https:')) else None)
        p.set_content(path.read_text(encoding='utf-8'))
        p.wait_for_function("document.querySelectorAll('#order li').length>0 || document.querySelector('.workspace').hidden")
        assert not p.is_hidden('.workspace'), p.inner_text('#description')
        return p

    path = folder/'plugins-demo.html'
    p = open_report(path)
    report = parse_html(path)
    # L'interface ne publie pas sa sélection. Exposer seulement la copie immuable du relevé au banc de test.
    p.evaluate('(v)=>{window.data=v}', report)
    verify_model(p, report)

    def stats():
        return [int(re.sub(r'\D','',x)) for x in p.locator('.tile strong').all_inner_texts()]

    def toggle(name):
        p.get_by_role("checkbox", name=name, exact=True).click()

    def download(selector):
        p.click('#export')
        with p.expect_download() as result:
            p.click(selector)
        return json.loads(result.value.path().read_bytes())

    def upload(name, data, mode="active", error=None):
        p.click('#checkFos' if mode=='fos' else '#import')
        if mode!='fos':
            p.select_option('#mode',mode)
        if data is not None:
            p.set_input_files('#file', {'name':name,'mimeType':'application/octet-stream','buffer':data})
        p.click('#apply')
        if error:
            p.wait_for_selector('#error')
            assert error.lower() in p.inner_text('#error').lower(),p.inner_text('#error')
            p.keyboard.press('Escape')
        p.wait_for_selector('#importer',state='hidden')

    assert stats() == [26,12,2,0,0]
    assert p.locator("#order li.blocked").count()==1
    p.click('#warning')
    assert 'climat.esm' in p.inner_text('#problems')
    p.click('#warning')
    p.click('#help')
    assert p.is_visible('#guide')
    p.keyboard.press('Escape')
    assert p.evaluate("document.activeElement.id")=='help'
    p.click('#duel')
    assert p.locator(".chain").count()==3
    p.click('#duel')
    p.locator('.chain summary').first.click()
    p.wait_for_selector('.chain[open] .trail li')
    assert p.locator('.trail li').count()==4
    assert p.locator('.trail li.winner').first.inner_text().find(PATCH)>=0
    assert '01000800' in p.inner_text('.trail')
    if pictures:
        p.screenshot(path=pictures/'plugins.png')
    for width in (320,360,390,421,480,520,540,700,701,820,990,991,1024,1160,1280,1440,1920):
        p.set_viewport_size({'width':width,'height':960})
        assert p.evaluate("document.documentElement.scrollWidth<=innerWidth"), width
        assert p.evaluate("Array.from(document.querySelectorAll('.tile')).every(t=>t.scrollWidth<=t.clientWidth+1)"), width
    p.set_viewport_size({'width':1440,'height':970})
    p.fill('#search','01000800')
    assert p.locator('.chain').count()==1
    p.fill('#search','lumiEres')
    assert p.locator('.chain').count()==12
    p.fill('#search','')
    p.select_option('#kind','DOOR')
    assert p.locator('.chain').count()>=1
    p.select_option('#kind','')
    p.select_option('#plugin',label=BROKEN)
    assert p.is_visible('#blank')
    p.click('#clear')
    assert p.is_hidden('#impact')
    p.select_option('#plugin',label=LIGHT)
    assert PATCH in p.inner_text('#consequences')
    assert BASE in p.inner_text('#parents') and LAND in p.inner_text('#parents')
    assert stats()[3]==0
    if pictures:
        p.screenshot(path=pictures/'retrait.png')
    p.click('#tryChange')
    assert PATCH in p.inner_text('#consequences') and 'rétablis' in p.inner_text('#consequences')
    assert stats()[3]>0 and not p.get_by_role('checkbox',name=LIGHT).is_checked()
    p.click('#tryChange')
    assert stats()[3]==0
    p.select_option('#plugin',value='')
    assert p.is_hidden('#impact')

    toggle(PATCH)
    assert stats()[3]==4
    p.locator('.tile').nth(3).click()
    assert p.locator('.chain').count()==4
    p.fill('#search','000800')
    changes=download('#differences')
    assert len(changes['changes'])==4
    assert all(x['before']['plugin']==PATCH for x in changes['changes'])
    p.fill('#search','')
    p.click('#pin')
    assert stats()[3]==0
    toggle(LIGHT)
    assert stats()[3]>0
    state=download('#save')
    assert PATCH not in state['baseline']['enabled'] and LIGHT not in state['current']['enabled']
    p.click('#initial')
    upload('scenario.json',json.dumps(state).encode(),'scenario')
    assert download('#save')==state
    p.click('#revert')
    assert not p.get_by_role('checkbox',name=PATCH).is_checked()
    toggle(PATCH)
    p.click('#pin')
    p.get_by_role('button',name='Descendre '+CENTRE).press('Enter')
    assert p.evaluate("document.activeElement.title")=='Descendre '+CENTRE
    assert stats()[3]==3
    p.click('#revert')
    toggle(LIGHT)
    assert 'Maître désactivé' in p.inner_text('#order')
    p.click('#repair')
    assert p.get_by_role('checkbox',name=LIGHT).is_checked()
    assert stats()[3]==0
    if p.is_enabled('#initial'):
        p.click('#initial')
    print('Filtres, 17 largeurs, priorité des versions, clavier et deux exports validés.')

    upload('plugins.txt',(folder/'selection.txt').read_bytes())
    assert '5 sur 8' in p.inner_text('#summary')
    upload('plugins.txt',b'\xef\xbb\xbf# profil\n*FalloutNV.esm\nJardins.esp\n')
    assert '1 sur 8' in p.inner_text('#summary')
    upload('ordre.txt','\n'.join([BASE,LAND,LIGHT,CENTRE]).encode(),'ordered')
    assert '4 sur 8' in p.inner_text('#summary')
    old=download('#save')
    for name,body,mode,error in [
        ('a',None,'active','Sélectionnez'),('m.txt',b'mod-inconnu.esp','active','absent'),
        ('a.txt',b'FalloutNV.esm\nFalloutnv.esm','active','deux fois'),
        ('a.txt',b'X'*6_500_000,'active','6 Mio'),('a.txt',b'','ordered','aucun'),
        ('x.json',b'not json','scenario','lisible'),('y.json',b'{}','scenario','inconnu'),
        ('z.fos',fake_list([BASE],47),'fos','v48'),('z.fos',b'FO3','fos','incohérente')
    ]:
        upload(name,body,mode,error)
    assert download('#save')==old
    order=[BASE,'Objet manquant.esp',LAND,CENTRE,LIGHT,GARDEN]
    upload('ancienne-partie.fos',fake_list(order),'fos')
    assert 'Objet manquant.esp' in p.inner_text('#fosNotices')
    assert 'Désactivés' in p.inner_text('#fosNotices')
    assert 'Rang relatif' in p.inner_text('#fosNotices')
    assert p.is_disabled('#useFos')
    assert 'ChampNonLu' not in p.content()
    assert download('#save')==old
    if pictures:
        p.screenshot(path=pictures/'sauvegarde.png')
    upload('nouvelle.fos',fake_list([BASE,LAND,CENTRE,LIGHT,PATCH]),'fos')
    p.click('#useFos')
    assert 'identiques' in p.inner_text('#fosState')
    assert '5 sur 8' in p.inner_text('#summary')
    p.click('#forget')
    assert p.is_hidden('#fos') and not p.inner_text('#fosNotices')
    assert not p.input_value('#file')
    print('Sélection CP1252, UTF-8, ordre explicite, comparaison FOS et neuf refus sans modifier le scénario.')
    p.close()
    if large:
        start=time.perf_counter()
        p=open_report(large)
        duration=time.perf_counter()-start
        assert stats()[0]==187526
        for width in (320,360,390,420,421,490,620,700,701,990,991,1160,1440):
            p.set_viewport_size({'width':width,'height':970})
            assert p.evaluate("document.documentElement.scrollWidth<=innerWidth"), width
            assert p.evaluate("Array.from(document.querySelectorAll('.tile')).every(t=>t.scrollWidth<=t.clientWidth+1)"), width
        p.set_viewport_size({'width':1440,'height':970})
        assert p.locator('.chain').count()==30 and p.is_disabled('#prev')
        p.click('#next')
        assert p.inner_text('#slice').startswith("31–60")
        p.click('#prev')
        toggle(PATCH)
        assert stats()[3]==4
        p.fill('#search','000800')
        assert p.locator('.chain').count()>=1
        print('Grand rapport de 187 526 objets, ouverture du banc en',round(duration,3),'s. Pagination et recherche conformes.')
        p.close()
    assert not errors,errors
    print("Aucune erreur JavaScript ni requête réseau.")


if __name__ == '__main__':
    cli=argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exemple",type=Path)
    cli.add_argument("--grand",type=Path,help="Rapport HTML du test --grand")
    cli.add_argument("--images",type=Path)
    args=cli.parse_args()
    if args.images:
        args.images.mkdir(exist_ok=True,parents=True)
    with sync_playwright() as pl:
        browser=pl.chromium.launch(headless=True,executable_path=shutil.which('chromium'))
        check(browser,args.exemple,args.grand,args.images)
        browser.close()
