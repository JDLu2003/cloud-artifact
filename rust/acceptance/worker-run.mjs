// 用仓库里真实的 Worker 处理一个请求，对象从目录里读取（目录由测试用的 S3 存储写出）。
// 用法：node worker-run.mjs <对象目录> <内容密钥> <URL>，输出 {"status","headers","body"}。
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { handle } from '../../worker/src/index.js';

const [root, key, url] = process.argv.slice(2);
const bucket = {
  async get(k) {
    let data;
    try { data = await readFile(join(root, k)); } catch { return null; }
    return { size: data.length, body: data, text: async () => data.toString('utf8') };
  },
};
const r = await handle(new Request(url), { BUCKET: bucket, CONTENT_KEY: key, PREFIX: '' });
const headers = {};
r.headers.forEach((v, k) => { headers[k] = v; });
process.stdout.write(JSON.stringify({ status: r.status, headers, body: await r.text() }));
