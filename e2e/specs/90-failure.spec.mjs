import { browser, $, $$, expect } from '@wdio/globals'
import { goto, shot, waitBoot, htmxAjax, runDir, waitMailRows } from '../support/helpers.mjs'
import fs from 'node:fs'
import path from 'node:path'

// 90：失败链路，独立于成功链路（00–07），按文件名顺序最后执行。
// 注入手段全部外部可控，不改应用配置、不依赖 mock 停机：
//   - mock 对 fail@ 开头收件人返回 550（发送走完整 failed 状态机）
//   - 不可达端口 / 空表单字段 / 非法迁移目标（htmx.ajax 直接 POST）
// 前置：成功链路已通过 01 配置并入信；本文件只在配置后的状态上验证
// 「失败必须被拒、状态必须可恢复」。

describe('90 失败链路', () => {
  it('F1 向导空字段提交：被拦截提示，不跳转完成页', async () => {
    await goto('/welcome/setup')
    await waitBoot()
    const res = await htmxAjax(
      'POST',
      '/welcome/setup/save',
      { account_prefix: '', password: '' },
      '#test-results',
    )
    expect(res.text).toContain('请填写邮箱账号与密码')
    expect(res.redirect).toBeNull()
    await shot('失败-向导空字段拦截')
  })

  it('F2 向导双通道失败（不可达端口）：未保存 + 已有配置不被覆盖', async () => {
    await goto('/welcome/setup')
    await waitBoot()
    const res = await htmxAjax(
      'POST',
      '/welcome/setup/save',
      {
        account_prefix: 'e2e',
        account_domain: 'corpmail.test',
        password: 'wrong-pw',
        display_name: '失败注入',
        smtp_host: '127.0.0.1',
        smtp_port: '1',
        smtp_security: 'plain',
        recv_host: '127.0.0.1',
        recv_port: '1',
        recv_security: 'plain',
      },
      '#test-results',
    )
    expect(res.text).toContain('未保存')
    expect(res.redirect).toBeNull()
    // 配置未被破坏：主列表仍可访问且有邮件（收发件端口/账号原样保留）
    await goto('/')
    await waitBoot()
    await waitMailRows() // T4/R6：ui:// 首帧竞态，等行挂载再断言
    expect((await $$('.mail-row')).length).toBeGreaterThan(0)
    await shot('失败-通道未保存且配置完好')
  })

  it('F3 迁移失败：空目标 / 同当前目录 / 目标已有库，均报错不切换', async () => {
    await goto('/settings/storage')
    await waitBoot()
    // 两个 .dir-path：[0]=「数据目录」（pending 目标，迁移后重启前显示旧值
    // 之外的新目录），[1]=「当前使用」。move_data_dir 的「相同」判定以
    // data_dir() 快照（=「当前使用」）为准，必须取后者
    const cur = await (await $$('.dir-path')).at(-1).getAttribute('title')
    expect(cur).toBeTruthy()

    // 目标已有库（与单测 ui_router.rs:556 同场景）
    const occupied = path.join(runDir(), 'occupied-data')
    fs.mkdirSync(occupied, { recursive: true })
    fs.writeFileSync(path.join(occupied, 'corpmail.db'), 'not a real db')

    let res = await htmxAjax('POST', '/settings/storage/move', { dest: '' }, '#settings-pane')
    expect(res.text).toContain('未选择目标目录')

    res = await htmxAjax('POST', '/settings/storage/move', { dest: cur }, '#settings-pane')
    expect(res.text).toContain('相同')

    res = await htmxAjax('POST', '/settings/storage/move', { dest: occupied }, '#settings-pane')
    expect(res.text).toContain('corpmail.db')
    // 当前使用与 pending 目标均未被非法目标污染
    const after = await $$('.dir-path')
    expect(await after.at(-1).getAttribute('title')).toBe(cur)
    expect(await after[0].getAttribute('title')).not.toBe(occupied)
    await shot('失败-迁移三连拒')
  })

  it('F3b 点击式迁移失败：错误可见且阻塞模态自动关闭', async () => {
    // A1/A2 回归：F3 用 htmxAjax 直发 URL 只看响应文本，绕过了真实按钮链。
    // 这里 mock 目录对话框（选一个已有 corpmail.db 的非法目标，不改应用状态），
    // 走 mbxMoveDataDir → fetch → 响应处理 → 关模态的完整链路。
    await goto('/settings/storage')
    await waitBoot()
    const occupied = path.join(runDir(), 'occupied-data')
    fs.mkdirSync(occupied, { recursive: true })
    fs.writeFileSync(path.join(occupied, 'corpmail.db'), 'not a real db')

    const armed = await browser.execute((dir) => {
      const t = window.__TAURI__
      if (!t || !t.dialog) return 'no-tauri'
      window.__MBX_DIALOG_ORIG__ = t.dialog.open
      const stub = async () => dir
      t.dialog.open = stub
      if (t.dialog.open !== stub) return 'no-stub'
      const btn = document.querySelector('[data-mbx-action="move-data-dir"]')
      if (!btn) return 'no-btn'

      // R6（复查审计）：遮罩由 mbxMigOpen 动态创建，且发生在 await dialog.open
      // 之后——点击瞬间同步读取必然拿不到（no-mask）。装 MutationObserver
      // 记录「是否曾经可见」：只要出现过就置位，不依赖轮询时序
      window.__MBX_MASK_SEEN__ = false
      const check = () => {
        const m = document.getElementById('migrate-mask')
        if (m && !m.hidden && getComputedStyle(m).display !== 'none') {
          window.__MBX_MASK_SEEN__ = true
        }
      }
      const obs = new MutationObserver(check)
      obs.observe(document.body, { childList: true, subtree: true, attributes: true })
      window.__MBX_MASK_OBS__ = obs

      // R4（复查审计）：mbxMigApplyPane fetch 换入 pane 后必须派发
      // htmx:afterSettle（detail.target = 换入节点），否则 rebaselineAll 无基线。
      // 在 body 上监听并记录事件形状，验证真实点击链路（非字符串断言）
      window.__SETTLE_EVENTS__ = []
      window.__SETTLE_LISTENER__ = (ev) => {
        window.__SETTLE_EVENTS__.push({
          type: ev.type,
          bubbles: ev.bubbles,
          targetId: ev.detail && ev.detail.target && ev.detail.target.id,
        })
      }
      document.body.addEventListener('htmx:afterSettle', window.__SETTLE_LISTENER__)
      btn.click()
      return 'clicked'
    }, occupied)
    expect(armed).toBe('clicked')

    // 入口修复：选完目录后先弹页面内确认（源/目标路径 + 冻结与重启提示），
    // 确认后才真正 POST 迁移。这里模拟用户点「确认迁移」。
    await browser.waitUntil(
      async () => await $('#mbx-leave-confirm [data-leave-ok]').isExisting(),
      { timeout: 5000, timeoutMsg: '迁移前置确认框未出现' },
    )
    await $('#mbx-leave-confirm [data-leave-ok]').click()

    try {
      // 启动校验失败 → 后端回完整 pane → 前端渲染错误并关闭模态
      await browser.waitUntil(async () => {
        const pane = await $('#settings-pane')
        return (await pane.getText()).includes('corpmail.db')
      }, { timeout: 8000, timeoutMsg: '启动失败的错误文案未渲染到存储 pane' })
      // 两段式第一段（R6）：模态必须真的出现过——旧断言只看「最终不可见」，
      // 模态从未创建时同样为 false，属假阳性
      expect(await browser.execute(() => window.__MBX_MASK_SEEN__ === true)).toBe(true)
      // hidden 必须真的生效（A2：作者样式 display:flex 会压过 UA [hidden]）。
      // R35：isDisplayed() 的负向断言不可靠——元素不存在也返回 false；改为
      // 直接读 hidden 属性 + computed display，两个条件必须同时成立。
      const maskState = await browser.execute(() => {
        const el = document.querySelector('#migrate-mask')
        if (!el) return { exists: false, hidden: false, display: 'flex' }
        return {
          exists: true,
          hidden: el.hidden === true,
          display: getComputedStyle(el).display,
        }
      })
      expect(maskState).toEqual({ exists: true, hidden: true, display: 'none' })
      // R4：真实 mbxMoveDataDir 换入存储 pane 后必须派发冒泡的 afterSettle，
      // detail.target 是换入的 #settings-pane（rebaselineAll 依赖它建基线）
      const settles = await browser.execute(() =>
        window.__SETTLE_EVENTS__.filter((e) => e.type === 'htmx:afterSettle'))
      expect(settles.length).toBeGreaterThan(0, 'pane 换入后应派发 afterSettle')
      expect(settles.some((e) => e.bubbles && e.targetId === 'settings-pane'))
        .toBe(true, `afterSettle 应冒泡且 detail.target=settings-pane（实际 ${JSON.stringify(settles)}）`)
      await shot('失败-点击式迁移错误可见且模态已关')
    } finally {
      await browser.execute(() => {
        if (window.__SETTLE_LISTENER__) {
          document.body.removeEventListener('htmx:afterSettle', window.__SETTLE_LISTENER__)
          delete window.__SETTLE_LISTENER__
        }
        delete window.__SETTLE_EVENTS__
        if (window.__MBX_MASK_OBS__) {
          window.__MBX_MASK_OBS__.disconnect()
          delete window.__MBX_MASK_OBS__
        }
        delete window.__MBX_MASK_SEEN__
        if (window.__TAURI__ && window.__MBX_DIALOG_ORIG__) {
          window.__TAURI__.dialog.open = window.__MBX_DIALOG_ORIG__
          delete window.__MBX_DIALOG_ORIG__
        }
      })
    }
  })

  it('F4 发送失败链路：fail@ 550 拒收 → failed 状态 → 重发回撰写页', async () => {
    await goto('/compose')
    await waitBoot()
    // 发送走 htmxAjax 而非点按钮：跳回列表后 app.js 首帧 replaceState 清掉
    // just_sent（防刷新重复提示），URL 里取不到 id；htmxAjax 直接读响应头
    // HX-Redirect（在任何前端清理之前），确定性拿到邮件 id
    const res = await htmxAjax('POST', '/compose/send', {
      to_addrs: 'fail@corpmail.test',
      subject: 'E2E 发送失败注入',
      body_text: 'mock SMTP 对该收件人返回 550，应走完整 failed 状态机。',
      body_mode: 'plain',
      scheduled_at: '',
    })
    expect(res.status).toBe(200)
    expect(res.redirect).toContain('just_sent=')
    const id = new URL(res.redirect, 'http://x/').searchParams.get('just_sent')
    expect(id).toBeTruthy()
    await shot('失败-已入队撤销窗')

    // 撤销窗 8s + 调度线程派发 + SMTP 550 → status=failed，error 落库。
    // 注意不能用 body.getText().includes('发送失败')：该驱动 getText 会把
    // <script> 文本一并返回（app.js:382 toast 文案含「发送失败」），任何页面
    // 都立刻误命中。用 execute 查状态条 DOM。
    await browser.waitUntil(
      async () => {
        await goto(`/emails/${id}`)
        return browser.execute(() => !!document.querySelector('.md-status.failed'))
      },
      { timeout: 45000, interval: 3000, timeoutMsg: '45s 内未进入 failed 状态（查 send worker 派发）' },
    )
    const status = await browser.execute(
      () => document.querySelector('.md-status.failed')?.textContent ?? '',
    )
    expect(status).toContain('发送失败')
    await shot('失败-详情页failed状态')

    // 重发入口：详情页按钮 → 回撰写页（预填主题）
    const resendBtn = await $('button[hx-post*="/resend"]')
    await expect(resendBtn).toBeExisting()
    await resendBtn.click()
    await browser.waitUntil(
      async () => (await browser.getUrl()).includes('/compose'),
      { timeoutMsg: '重发未回撰写页' },
    )
    await waitBoot()
    expect(await $('input[name="subject"]').getValue()).toContain('E2E 发送失败注入')
    await shot('失败-重发回撰写页')
  })

  it('F5 导出空目标：toast 提示未选择保存位置，不落盘', async () => {
    await goto('/')
    await waitBoot()
    await waitMailRows() // T4
    const rows = await $$('.mail-row')
    expect(rows.length).toBeGreaterThan(0)
    const id = await rows[0].getAttribute('data-mail-id')
    const res = await htmxAjax('POST', `/emails/${id}/export-eml`, { dest: '' })
    expect(res.text).toContain('未选择保存位置')
    // Markdown 导出同一入口逻辑
    const res2 = await htmxAjax('POST', `/emails/${id}/export-md`, { dest: '  ' })
    expect(res2.text).toContain('未选择保存位置')
    await shot('失败-导出空目标拦截')
  })
})
