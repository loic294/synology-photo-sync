// DSM provides Vue and the desktop window components.
SYNO.namespace('SYNO.SDS.App.TwinSync')
SYNO.SDS.App.TwinSync.Instance = Vue.extend({
  render(h) {
    const launch = '/webman/3rdparty/TwinSync/launch.cgi'
    return h('v-app-instance', {props: {className: 'SYNO.SDS.App.TwinSync.Instance'}}, [
      h('v-app-window', {
        ref: 'appWindow',
        props: {
          synoId: 'SYNO.SDS.App.TwinSync.Window',
          width: 1120, height: 740, resizable: true, maximizable: true,
        },
      }, [
        h('div', {style: {display: 'flex', flexDirection: 'column', height: '100%'}}, [
          h('a', {
            attrs: {href: launch, target: '_blank', rel: 'noopener noreferrer'},
            style: {alignSelf: 'flex-end', padding: '6px 12px'},
          }, 'Open in browser'),
          h('iframe', {
            attrs: {src: launch + '?window=1', title: 'TwinSync'},
            style: {flex: '1', width: '100%', minHeight: '0', border: '0'},
          }),
        ]),
      ]),
    ])
  },
})
