// SPDX-License-Identifier: MIT
//
// Decoder jobs in submission order, run by one thread (umd_decoder.c). The
// caller pushes and takes back under a lock of its own. Only `todo`, `done`
// and `broken` are shared with the thread. tests/windows-pvg/video-queue.c
// runs this on the host.
#ifndef RUXN_VIDEO_QUEUE_H
#define RUXN_VIDEO_QUEUE_H

#define VIDEO_QUEUE_LOOK 500	// ms between looks at whether the thread still lives

struct video_job {
	struct video_job *next;
	BOOL done, ok;
};

struct video_queue {
	SRWLOCK lock;
	CONDITION_VARIABLE work, done;
	struct video_job *first, *last, *todo;
	UINT count;
	BOOL stop, broken, gone;
	HANDLE thread;	// NULL: push runs the job itself
	HMODULE module;	// this DLL, held by the thread
	void *owner;
	BOOL (*run)(void *owner, struct video_job *job);
};

// After a failure the later pictures' references are wrong or missing. Let
// them fail as well until the caller has taken everything back.
static void video_queue_run(struct video_queue *q, struct video_job *job)
{
	BOOL ok = !q->broken && q->run(q->owner, job);

	AcquireSRWLockExclusive(&q->lock);
	job->ok = ok;
	if (!ok) q->broken = TRUE;
	q->todo = job->next;
	job->done = TRUE;
	ReleaseSRWLockExclusive(&q->lock);
	WakeAllConditionVariable(&q->done);
}

static DWORD WINAPI video_queue_thread(void *arg)
{
	struct video_queue *q = arg;

	for (;;) {
		AcquireSRWLockExclusive(&q->lock);
		while (!q->todo && !q->stop) SleepConditionVariableSRW(&q->work, &q->lock, INFINITE, 0);
		struct video_job *job = q->todo;
		if (!job) {
			// The owner may be in DllMain, which a thread needs to
			// end. It waits for this instead and then frees q.
			HMODULE module = q->module;
			q->gone = TRUE;
			WakeAllConditionVariable(&q->done);
			ReleaseSRWLockExclusive(&q->lock);
			FreeLibraryAndExitThread(module, 0);
		}
		ReleaseSRWLockExclusive(&q->lock);
		video_queue_run(q, job);
	}
}

static void video_queue_push(struct video_queue *q, struct video_job *job)
{
	job->next = NULL;
	job->done = job->ok = FALSE;
	AcquireSRWLockExclusive(&q->lock);
	if (q->last) q->last->next = job;
	else q->first = job;
	q->last = job;
	if (!q->todo) q->todo = job;
	q->count++;
	ReleaseSRWLockExclusive(&q->lock);
	if (q->thread) WakeConditionVariable(&q->work);
	else video_queue_run(q, job);
}

// Windows ends the other threads of a process before it unloads the DLLs.
static BOOL video_queue_killed(const struct video_queue *q)
{
	return q->thread && WaitForSingleObject(q->thread, 0) == WAIT_OBJECT_0;
}

// Takes back the oldest job. Without `wait` only a finished one.
static struct video_job *video_queue_take(struct video_queue *q, BOOL wait)
{
	AcquireSRWLockExclusive(&q->lock);
	struct video_job *job = q->first;
	while (job && !job->done && wait) {
		SleepConditionVariableSRW(&q->done, &q->lock, VIDEO_QUEUE_LOOK, 0);
		if (!job->done && video_queue_killed(q)) {
			q->todo = job->next;
			job->done = q->broken = TRUE;
		}
	}
	if (job && !job->done) job = NULL;
	if (job) {
		q->first = job->next;
		if (!q->first) q->last = NULL;
		if (!--q->count) q->broken = FALSE;
	}
	ReleaseSRWLockExclusive(&q->lock);
	return job;
}

static void video_queue_start(struct video_queue *q, void *owner, BOOL (*run)(void *, struct video_job *), BOOL threaded)
{
	q->owner = owner;
	q->run = run;
	q->thread = NULL;
	if (!threaded || !GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
					     (LPCWSTR)(void *)video_queue_thread, &q->module)) return;
	q->thread = CreateThread(NULL, 0, video_queue_thread, q, 0, NULL);
	if (!q->thread) FreeLibrary(q->module);
}

// The caller has taken every job back.
static void video_queue_end(struct video_queue *q)
{
	if (!q->thread) return;
	AcquireSRWLockExclusive(&q->lock);
	q->stop = TRUE;
	WakeConditionVariable(&q->work);
	while (!q->gone && !video_queue_killed(q))
		SleepConditionVariableSRW(&q->done, &q->lock, VIDEO_QUEUE_LOOK, 0);
	ReleaseSRWLockExclusive(&q->lock);
	CloseHandle(q->thread);
	q->thread = NULL;
}

#endif
