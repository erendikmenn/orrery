// The Python JSON-lines bridge owns provider selection, retry and fallback.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

export class ProviderChain {
  constructor() {
    this.process = spawn('uv', ['run', '--directory', fileURLToPath(new URL('../../../python', import.meta.url)), '--locked', 'python', '-m', 'orrery_e2e.providers'], { stdio: ['pipe', 'pipe', 'inherit'] });
    this.pending = [];
    createInterface({ input: this.process.stdout }).on('line', line => {
      const waiter = this.pending.shift();
      if (waiter) waiter.resolve(JSON.parse(line));
    });
    const fail = () => {
      for (const waiter of this.pending.splice(0)) waiter.reject(new Error('provider bridge stopped'));
    };
    this.process.on('exit', fail);
    this.process.on('error', fail);
  }
  request(command) {
    return new Promise((resolve, reject) => {
      this.pending.push({ resolve, reject });
      this.process.stdin.write(JSON.stringify(command) + '\n');
    });
  }
  async select() {
    const result = await this.request({ action: 'select' });
    if (result.error) throw new Error(result.error);
    return result;
  }
  async complete(body) {
    const result = await this.request({ action: 'complete', body });
    if (result.error || result.skip) throw new Error(result.error || result.skip);
    return result.response;
  }
  close() { this.process.stdin.end(); }
}
