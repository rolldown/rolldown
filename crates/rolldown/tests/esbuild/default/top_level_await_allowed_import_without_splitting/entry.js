let evaluated = false
let resolved = false
import('./a')
import('./b')
import('./c')
import('./entry').then(() => {
  if (!evaluated) throw new Error('Self-import resolved before evaluation finished')
  resolved = true
})
await 0
await 0
evaluated = true
setTimeout(() => {
  if (!resolved) throw new Error('Self-import did not resolve')
})
