/** A piece of work; `current` tells whether it still counts (not stopped). */
export type Job = (current: () => boolean) => Promise<void>;

/** One job at a time. One asked for while another runs follows it, only the
 * last of several. Each request ends when no job is left. Jobs report their
 * own errors. */
export class LastRequest {
  #turn = 0;
  #running = false;
  #next: Job | null = null;
  #ended: Promise<void> = Promise.resolve();

  run(job: Job): Promise<void> {
    if (this.#running) this.#next = job;
    else this.#ended = this.#start(job);
    return this.#ended;
  }

  /** Ends with the jobs asked for until now. */
  get ended(): Promise<void> {
    return this.#ended;
  }

  async #start(job: Job): Promise<void> {
    const turn = ++this.#turn;
    const current = () => turn === this.#turn;
    this.#running = true;
    for (let next: Job | null = job; next && current(); next = this.#next) {
      this.#next = null;
      await next(current);
    }
    if (current()) this.#running = false;
  }

  /** The running job no longer counts and none follows it: the next one
   * asked for starts at once. */
  stop(): void {
    this.#turn++;
    this.#running = false;
    this.#next = null;
  }
}
