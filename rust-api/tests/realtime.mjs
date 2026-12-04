// 使用测试凭据验证浏览器 WebSocket、私有频道授权和已签名的服务端推送。
import assert from 'node:assert/strict'
import { createHash, createHmac, randomUUID } from 'node:crypto'
import { on } from 'node:events'

const [api, reverb] = process.argv.slice(2)
assert.equal(new URL(api).hostname, '127.0.0.1')
assert.equal(new URL(reverb).hostname, '127.0.0.1')
const appId = 'fixture-reverb'
const key = 'fixture-key'
const secret = 'fixture-secret'
const sign = message => createHmac('sha256', secret).update(message).digest('hex')

async function post(path, payload, token, expected = 200) {
  const headers = { Accept: 'application/json', 'Content-Type': 'application/json' }
  if (token) headers.Authorization = `Bearer ${token}`
  const response = await fetch(api + path, { method: 'POST', headers, body: JSON.stringify(payload) })
  const result = await response.json()
  assert.equal(response.status, expected, JSON.stringify(result))
  return result
}

const signup = async () => {
  const password = 'reverb-fixture-123'
  return (await post('/api/register', {
    email: `reverb-${randomUUID()}@example.test`, name: 'Reverb 测试',
    password, password_confirmation: password,
  }, undefined, 201)).data
}
const owner = await signup()
const other = await signup()
const socket = new WebSocket(`${reverb.replace(/^http/, 'ws')}/app/${key}?protocol=7&client=js&version=8.4.0`)
const messages = on(socket, 'message', { signal: AbortSignal.timeout(10000) })
const receive = async () => JSON.parse((await messages.next()).value[0].data)

try {
  const connected = await receive()
  assert.equal(connected.event, 'pusher:connection_established')
  const { socket_id: socketId } = JSON.parse(connected.data)
  const channel = `private-user.${owner.user.id}.uploads`
  const authPayload = { socket_id: socketId, channel_name: channel }
  await post('/api/broadcasting/auth', authPayload, other.token, 403)
  await post('/api/broadcasting/auth', authPayload, undefined, 401)
  const { auth } = await post('/api/broadcasting/auth', authPayload, owner.token)
  assert.equal(auth, `${key}:${sign(`${socketId}:${channel}`)}`)
  socket.send(JSON.stringify({ event: 'pusher:subscribe', data: { channel, auth } }))
  const subscribed = await receive()
  assert.equal(subscribed.event, 'pusher_internal:subscription_succeeded')
  assert.equal(subscribed.channel, channel)

  const event = { status: 'done', item_id: 42 }
  const body = JSON.stringify({ name: 'rmbg.status.updated', channels: [channel], data: JSON.stringify(event) })
  const path = `/apps/${appId}/events`
  const query = new URLSearchParams({
    auth_key: key,
    auth_timestamp: String(Math.floor(Date.now() / 1000)),
    auth_version: '1.0',
    body_md5: createHash('md5').update(body).digest('hex'),
  })
  const signature = sign(`POST\n${path}\n${query}`)
  const response = await fetch(`${reverb}${path}?${query}&auth_signature=${signature}`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body,
  })
  assert.equal(response.status, 200, await response.text())
  const received = await receive()
  assert.equal(received.event, 'rmbg.status.updated')
  assert.deepEqual(JSON.parse(received.data), event)
  console.log('Rust Reverb 握手、同用户私有订阅、跨用户拒绝和事件投递通过')
} finally {
  socket.close()
  await messages.return()
}
