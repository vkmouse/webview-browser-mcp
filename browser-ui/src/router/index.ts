import { createRouter, createWebHashHistory } from 'vue-router'
import PanelView from '../views/PanelView.vue'

// 用 hash 模式：custom protocol 只會提供實際存在的檔案，
// 其他路徑都是 404，history 模式重新整理會壞掉。
export default createRouter({
  history: createWebHashHistory(),
  routes: [{ path: '/', name: 'panel', component: PanelView }],
})
