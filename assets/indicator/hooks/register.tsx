import type { Register } from 'claude-code'

// Written by `delias install` and kept by `delias doctor`, which put the
// daemon's own address here. It asks the daemon about this session every two
// seconds; nothing leaves the machine.
const BASE = 'http://127.0.0.1:5757'

// Whose memory this shows: the daemon of another home does not answer it.
const HOME = ''

export const register: Register = on => {
  // What the indicator says now; undefined until the daemon was first asked.
  let line: string | undefined

  // One poll per session, however often the session restarts its hooks.
  let polling = false

  on('session.start', async ($, e, next) => {
    const result = await next(e)
    if (polling) return result
    polling = true
    const ask = async () => {
      let said = '◌ delias down'
      try {
        const id = await $.session.id()
        const r = await $.http.fetch(`${BASE}/api/indicator?session=${encodeURIComponent(id)}`, {
          headers: { 'X-Delias-Home': HOME },
          timeoutMs: 1500,
        })
        if (r.ok) {
          const s = JSON.parse(r.text)
          const mark = s.mode === 'work' ? '❖' : s.mode === 'off' ? '◇' : '◆'
          said = `${mark} delias ${s.mode} · ${s.found} found now · ${s.saved} saved this session`
        }
      } catch {}
      if (said !== line) {
        line = said
        $.ui.invalidate('ui.render')
      }
    }
    void ask()
    $.clock.every(2000, ask)
    return result
  })

  // In the terminal: a row under the user's own status line, or after it
  // when there is no row to spare.
  on('ui.render', { component: 'StatusLine' }, ($, e, next) => {
    if (line === undefined) return next(e)
    const own = e.props.text
    const rows = own ? own.split('\n').length : 0
    const text = !own ? line : rows < e.props.maxRows ? `${own}\n${line}` : `${own} · ${line}`
    return next({ ...e, props: { ...e.props, text } })
  })

  // Elsewhere (the desktop app), where no status line is drawn: a dim row
  // above the prompt.
  on('ui.render', { component: 'AbovePrompt' }, ($, e, next) => {
    if (e.surface === 'terminal' || line === undefined || e.props.hasSurvey) return next(e)
    const { Text } = $.ui.resolve(e)
    return <Text dimColor>{line}</Text>
  })
}
