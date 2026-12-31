// DSM provides Vue and the desktop window components.
SYNO.namespace('SYNO.SDS.App.TwinSync')
SYNO.SDS.App.TwinSync.Instance = Vue.extend({
  render(h) {
    return h('v-app-instance', {props: {className: 'SYNO.SDS.App.TwinSync.Instance'}}, [
      h('v-app-window', {
        ref: 'appWindow',
        props: {
          synoId: 'SYNO.SDS.App.TwinSync.Window',
          width: 1120, height: 740, resizable: true, maximizable: true,
        },
      }, [
        h('iframe', {
          attrs: {src: '/twinsync/', title: 'TwinSync'},
          style: {display: 'block', width: '100%', height: '100%', border: '0'},
        }),
      ]),
    ])
  },
})
