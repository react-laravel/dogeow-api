use laravel::cache;
use laravel::schedule::Schedule;
use laravel::time::ToSpan;

pub fn schedule(schedule: &mut Schedule) {
    schedule
        .call(heartbeat)
        .name("scheduler-heartbeat")
        .every_minute()
        .without_overlapping();
}

async fn heartbeat() -> laravel::Result<()> {
    let value = laravel::now().in_tz("Asia/Shanghai")?;
    cache::put(
        "scheduler:heartbeat",
        value.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        10.minutes(),
    )
    .await
}
