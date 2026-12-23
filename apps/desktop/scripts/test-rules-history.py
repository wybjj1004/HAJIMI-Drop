"""可选 UI 回归：py -3.12 -I apps/desktop/scripts/test-rules-history.py
需要 Python Playwright 和 Chromium；可用 --browser 指定已安装的 Chromium 可执行文件。
"""
import argparse
import json
import subprocess
from pathlib import Path

from playwright.sync_api import sync_playwright

DESKTOP = Path(__file__).resolve().parents[1]
WIDTHS = (320, 400, 560, 720, 721, 800, 960, 1024, 1200, 1440)
# 修改点：仅启动本机临时 Vite，复用生产视图；不连接桌面进程或真实文件账本。
SERVER = """
import {createServer} from 'vite';
const server = await createServer({configFile: false, logLevel: 'silent',
  server: {port: 0, host: '127.0.0.1', hmr: false}});
await server.listen();
console.log(server.resolvedUrls.local[0]);
"""
FIXTURE = """async ({messages, theme}) => {
  document.documentElement.dataset.theme = theme;
  const rulesView = await import('/src/views/RulesView.ts');
  const historyView = await import('/src/views/HistoryView.ts');
  const {createBuiltinPresetRules} = await import('/src/views/ruleForm.ts');
  const {translator} = await import('/src/i18n/index.ts');
  const path = 'D:/' + 'very_long_folder'.repeat(13);
  const rules = createBuiltinPresetRules([], translator({messages}), path);
  rules[0].name = 'verylongname'.repeat(12);
  rules[0].continue_matching = true;
  rules[0].conditions.push(rules[1].conditions[0]);
  const json = JSON.stringify({schema_version: 1, id: 'main', name: 'Demo', rules});
  const row = {id: 100, run_id: 99, profile_id: 'main', rule: 'abc'.repeat(80),
    phase: 'execution', action: 'action.move', status: 'succeeded', committed: true,
    source: path, target: path + '/target', time: Date.now(), message: {key: '', params: {}},
    undo_state: 'available'};
  window.filters = [];
  window.undos = [];
  window.removed = [];
  window.saved = [];
  window.original = json;
  window.__TAURI_INTERNALS__ = {invoke: async (command, args) => {
    switch (command) {
      case 'get_profiles':
        return window.blank ? {profiles: [], json: null, path: null}
          : {profiles: [['main', path], ['other', 'Test']], path, json};
      case 'save_profile':
        saved.push(JSON.parse(args.json));
        return {profiles: [['main', path], ['other', 'Test']], path, json: args.json};
      case 'delete_profile':
        removed.push(args);
        return {profiles: [['other', 'Test']], path, json: JSON.stringify({...JSON.parse(json), id:'other', name:'Test'})};
      case 'get_history':
        filters.push(args.filter);
        return [row, {...row, id: 101, rule: '_ignored', phase: 'observation',
          committed: false, undo_state: 'not_applied', target: null}];
      case 'undo_history':
        undos.push(args);
        return {results: [{execution_record_id: 100, status: 'succeeded',
          message: {key: 'journal.noActions', params: {}}}], uncertain: false, cleanup_failures: 0};
      default: throw Error(command);
    }
  }};
  rulesView.renderRules({messages});
  await rulesView.loadRules();
  historyView.renderHistory({messages});
  await historyView.loadHistory();
  window.showEmpty = () => { window.blank = true; return rulesView.loadRules(); };
}"""


def messages_for(lang):
    catalog = (DESKTOP.parents[1] / 'locales' / f'{lang}.json').read_text(encoding='utf-8')
    return {f'{section}.{key}': value for section, group in json.loads(catalog).items()
            if isinstance(group, dict) for key, value in group.items() if isinstance(value, str)}


def check_widths(page, selector):
    for width in WIDTHS:
        page.set_viewport_size({'width': width, 'height': 850})
        overflow = page.evaluate('''() => [...document.querySelectorAll(`.content, .editor-dialog-body,
          .editor-dialog-head, .editor-dialog-tabs-slot, .rule-card, .history-panel, .history-entry,
          .history-toolbar, dialog.history-confirm-dialog, .preset-library-card,
          .profile-bar, .preset-preview-card, .undo-report, .editor-dialog-foot`)]
          .filter(e => e.clientWidth && e.scrollWidth > e.clientWidth + 1).map(e => e.className)''')
        assert not overflow, (selector, width, overflow)
        heights = page.locator(selector).evaluate_all('els => els.map(el => el.offsetHeight)')
        assert heights and min(heights) > 0 and max(heights) - min(heights) < 3, (selector, width, heights)
        if selector == '.rule-card':
            assert page.evaluate('''() => [...document.querySelectorAll('.rule-cond-detail, .rule-dest-chip')]
                .every(e => e.clientWidth > 24)'''), ('invisible summary', width)


def check_views(page, messages):
    edit = page.locator('.rule-card').first.get_by_role('button', name=messages['rules.rule_edit'], exact=True)
    assert page.locator('.rule-card').count() > 2
    check_widths(page, '.rule-card')
    edit.click()
    for tab in page.locator('dialog .editor-tab').all():
        tab.click()
        check_widths(page, 'dialog.rule-editor-dialog')
    page.keyboard.press('Escape')
    page.locator('dialog.rule-editor-dialog').wait_for(state='hidden')
    assert edit.evaluate('el => el === document.activeElement'), 'Esc did not return focus'
    edit.click()
    page.locator('dialog .editor-dialog-foot .primary').click()
    assert edit.evaluate('el => el === document.activeElement'), 'Done did not return focus after redraw'
    page.locator('.rule-list-actions button').first.click()
    page.locator('.preset-library-dialog input').first.fill('D:/' + 'longfolder' * 25)
    check_widths(page, '.preset-library-card')
    page.keyboard.press('Escape')
    # 修改点：用生产表单验证预设、适用对象和多步动作保存后没有被紧凑界面裁掉。
    def control(key):
        return page.get_by_role('button', name=messages['rules.' + key], exact=True)

    assert page.locator('.profile-manager').count() == 1
    assert page.locator('.rule-card').first.bounding_box()['height'] < 90
    control('rule_add').click()
    chips = page.locator('dialog .preset-chip-fill')
    assert chips.count() == 8
    chips.first.click()
    page.locator('dialog .preset-chip-add').nth(1).click()
    pattern = page.locator('.quick-match-input').input_value()
    assert pattern
    page.locator('dialog .editor-tab').last.click()
    targets = page.get_by_role('radiogroup', name=messages['rules.target_kind']).get_by_role('radio')
    assert targets.count() == 3
    for i in [1, 0, 2, 1]:
        targets.nth(i).click()
        assert targets.nth(i).get_attribute('aria-checked') == 'true'
    control('condition_add').click()
    control('action_add').click()
    page.locator('dialog .editor-tab').first.click()
    assert page.locator('.quick-match-input').input_value() == pattern
    page.locator('dialog .editor-dialog-foot .primary').click()
    assert page.locator('.profile-delete').is_disabled()
    page.locator('.rule-footer .primary').click()
    page.wait_for_function('saved.length === 1')
    saved = page.evaluate('saved[0].rules')
    assert saved[:-1] == page.evaluate('JSON.parse(original).rules')
    assert saved[-1]['target_kind'] == 'directory' and len(saved[-1]['actions']) == 2
    assert len(saved[-1]['conditions']) >= 2
    page.locator('.profile-manager').click()
    page.locator('.profile-delete').click()
    page.keyboard.press('Escape')
    assert page.evaluate('removed.length') == 0
    page.locator('.profile-delete').click()
    page.locator('dialog.rule-actions-dialog .danger-primary').click()
    page.wait_for_function('removed.length === 1')
    assert page.locator('.profile-bar select').input_value() == 'other'
    page.evaluate('showEmpty()')
    check_widths(page, '.preset-preview-card')
    page.evaluate("document.querySelector('#rules').hidden = true; document.querySelector('#history').hidden = false")
    page.locator('.history-date-toggle').click()
    page.locator('#history [role=radio]').first.focus()
    for key, group in [('ArrowLeft', 'failed'), ('ArrowRight', None), ('ArrowRight', 'executed'),
                       ('ArrowDown', 'unmatched_ignored'), ('ArrowUp', 'executed')]:
        page.keyboard.press(key)
        assert page.evaluate('''() => document.activeElement.matches('[role=radio][aria-checked=true]')
          && document.querySelectorAll('#history [role=radio][tabindex="0"]').length === 1'''), key
        assert page.evaluate('filters.at(-1).status_group ?? null') == group, key
    # 修改点：适配新版历史页紧凑行、详情展开整批撤销、原生确认弹窗和结果保留。
    page.locator('.history-details-toggle').first.click()
    page.locator('#history button[data-batch]').first.click()
    check_widths(page, 'dialog.history-confirm-dialog')
    page.locator('dialog.history-confirm-dialog [data-cancel-undo]').click()
    assert page.evaluate('undos') == []
    page.locator('#history button[data-undo]').first.click()
    page.locator('dialog.history-confirm-dialog [data-confirm-undo]').click()
    assert page.evaluate('undos') == [{'run': 99, 'id': 100}]
    check_widths(page, '.undo-report')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--browser')
    args = parser.parse_args()
    with subprocess.Popen(['node', '--input-type=module', '-e', SERVER], cwd=DESKTOP,
                          stdout=subprocess.PIPE, text=True) as server:
        try:
            url = server.stdout.readline().strip()
            assert url.startswith('http://127.0.0.1:'), url
            with sync_playwright() as pw:
                browser = pw.chromium.launch(headless=True, executable_path=args.browser)
                for lang, theme in [('zh-CN', 'light'), ('en-US', 'dark')]:
                    page = browser.new_page(locale=lang)
                    errors = []
                    page.on('pageerror', lambda error: errors.append(str(error)))
                    page.set_default_timeout(5000)
                    page.route('**/src/main.ts*', lambda route: route.fulfill(content_type='application/javascript', body=''))
                    page.goto(url)
                    messages = messages_for(lang)
                    page.evaluate(FIXTURE, {'messages': messages, 'theme': theme})
                    check_views(page, messages)
                    assert not errors, errors
                    page.close()
                    print(f'{lang} {theme}: {len(WIDTHS)} widths, focus and undo OK')
                browser.close()
        finally:
            server.terminate()


if __name__ == '__main__':
    main()
