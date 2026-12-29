//! What a workflow may consist of, and the one that comes with LiliaCode.

use std::collections::HashSet;

use lilia_contracts::{
    AgentStep, ConditionOutcome, ConditionStep, ConfirmStep, ProductRole, StepCondition, WaitStep,
    WorkflowAction, WorkflowDefinition, WorkflowStep,
};

/// Runs of the built-in workflow have this workflow id; there is no such entity.
pub const TEMPLATE_ID: &str = "template.implement-review-test";
pub const TEMPLATE_NAME: &str = "实现、审查、测试";
/// Raise it with every change of [`template`]: runs refer to the version they started with.
pub const TEMPLATE_VERSION: u64 = 1;

pub const READ_ONLY: &str = "read_only";
const MOST_STEPS: usize = 30;
const MOST_ROUNDS: u32 = 5;
const MOST_RETRIES: u32 = 5;
const LONGEST_RETRY_SECS: u32 = 60 * 60 * 24;
const MOST_MINUTES: u32 = 60 * 24 * 30;

/// Why a workflow cannot be used, in words for the user.
pub fn check_definition(definition: &WorkflowDefinition, has_task: bool) -> Result<(), String> {
    let steps = &definition.steps;
    if steps.is_empty() {
        return Err("至少需要一个步骤".into());
    }
    if steps.len() > MOST_STEPS {
        return Err(format!("最多 {MOST_STEPS} 个步骤"));
    }
    let mut ids = HashSet::new();
    for (index, step) in steps.iter().enumerate() {
        let refused = |why: &str| Err(format!("第 {} 步：{why}", index + 1));
        if step.id.trim().is_empty() || !ids.insert(&step.id) {
            return refused("步骤标识重复");
        }
        let is_earlier_agent = |id: &str| {
            steps[..index]
                .iter()
                .any(|step| step.id == id && matches!(step.action, WorkflowAction::Agent(_)))
        };
        match &step.action {
            WorkflowAction::Agent(agent) => {
                if agent.prompt.trim().is_empty() {
                    return refused("还没有写要做什么");
                }
                if agent.agent.is_some() && has_task {
                    return refused("有对应任务的自动化按角色选择代理");
                }
                if let Some(retry) = agent.retry {
                    if !(1..=MOST_RETRIES).contains(&retry.times) {
                        return refused(&format!("自动重试的次数应为 1 到 {MOST_RETRIES}"));
                    }
                    if !(1..=LONGEST_RETRY_SECS).contains(&retry.after_secs) {
                        return refused("自动重试的间隔应在一天以内");
                    }
                }
            }
            WorkflowAction::Condition(condition) => {
                match &condition.when {
                    StepCondition::Result { step, .. } if !is_earlier_agent(step) => {
                        return refused("条件引用的步骤不在它前面");
                    }
                    StepCondition::TaskStatus { .. } if !has_task => {
                        return refused("这个自动化没有对应的任务，不能按任务状态判断");
                    }
                    _ => {}
                }
                if let ConditionOutcome::GoBack { step, times } = &condition.then {
                    if !is_earlier_agent(step) {
                        return refused("只能回到前面的代理步骤");
                    }
                    if !(1..=MOST_ROUNDS).contains(times) {
                        return refused(&format!("返回的次数应为 1 到 {MOST_ROUNDS}"));
                    }
                }
            }
            WorkflowAction::Confirm(confirm) => {
                if confirm.question.trim().is_empty() {
                    return refused("还没有写要确认什么");
                }
                if let Some(target) = &confirm.send_back_to
                    && !is_earlier_agent(target)
                {
                    return refused("只能退回到前面的代理步骤");
                }
            }
            WorkflowAction::Wait(WaitStep::Elapsed { minutes }) => {
                if !(1..=MOST_MINUTES).contains(minutes) {
                    return refused("等待时间应为 1 分钟到 30 天");
                }
            }
            WorkflowAction::Wait(WaitStep::TimeOfDay { time, .. }) => {
                if minute_of_day(time).is_none() {
                    return refused("时间应写成 09:00 这样");
                }
            }
            WorkflowAction::Wait(WaitStep::Task { .. }) => {
                if !has_task {
                    return refused("这个自动化没有对应的任务，不能等待任务");
                }
            }
        }
    }
    Ok(())
}

/// The minutes since midnight of a time such as `09:00`.
pub fn minute_of_day(time: &str) -> Option<u32> {
    let (hours, minutes) = time.trim().split_once(':')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number(hours) || !is_number(minutes) || minutes.len() != 2 {
        return None;
    }
    let (hours, minutes) = (hours.parse::<u32>().ok()?, minutes.parse::<u32>().ok()?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

/// Whether the agent of a step has to say if it found problems.
pub fn asks_for_problems(definition: &WorkflowDefinition, step: &WorkflowStep) -> bool {
    let WorkflowAction::Agent(agent) = &step.action else {
        return false;
    };
    let decides = |other: &WorkflowStep| {
        matches!(&other.action, WorkflowAction::Condition(ConditionStep {
            when: StepCondition::Result { step: asked, .. },
            ..
        }) if *asked == step.id)
    };
    agent.asks_for_problems || definition.steps.iter().any(decides)
}

/// Started from a task: 实现、审查、测试, then the user confirms, then a summary.
pub fn template() -> WorkflowDefinition {
    let agent = |role: Option<ProductRole>, read_only: bool, checks: bool, prompt: &str| {
        WorkflowAction::Agent(AgentStep {
            prompt: prompt.into(),
            permission_mode: read_only.then(|| READ_ONLY.into()),
            role,
            agent: None,
            asks_for_problems: checks,
            retry: None,
        })
    };
    let step = |id: &str, name: &str, action| WorkflowStep {
        id: id.into(),
        name: name.into(),
        action,
    };
    WorkflowDefinition {
        steps: vec![
            step(
                "implement",
                "实现",
                agent(
                    Some(ProductRole::Implement),
                    false,
                    false,
                    "完成下面的任务。改动只限于任务需要的范围。\n\
                     最后的回答第一行用一句话说明改了什么，之后说明关键取舍和没有完成的部分。",
                ),
            ),
            step(
                "review",
                "审查",
                agent(
                    Some(ProductRole::Review),
                    true,
                    true,
                    "审查为下面的任务所做的改动，不要修改任何文件。\
                     对照任务的说明和完成条件，检查改动是否正确、完整，有没有引入新的问题。\n\
                     最后的回答第一行用一句话写出结果，之后逐条列出必须修改的问题和位置。\
                     不影响任务的建议不算问题。",
                ),
            ),
            step(
                "review-result",
                "审查结果",
                WorkflowAction::Condition(ConditionStep {
                    when: StepCondition::Result {
                        step: "review".into(),
                        problems: true,
                    },
                    then: ConditionOutcome::GoBack {
                        step: "implement".into(),
                        times: 2,
                    },
                }),
            ),
            step(
                "test",
                "测试",
                agent(
                    Some(ProductRole::Test),
                    false,
                    true,
                    "测试为下面的任务所做的改动，不要修改代码。运行与改动有关的测试和检查。\n\
                     最后的回答第一行用一句话写出结果，例如通过了多少项，之后说明运行了什么、\
                     哪些失败以及原因、哪些没有测试。有失败或没有测试到的关键部分都算问题。",
                ),
            ),
            step(
                "confirm",
                "由你确认结果",
                WorkflowAction::Confirm(ConfirmStep {
                    question: "结果是否符合要求？".into(),
                    send_back_to: Some("implement".into()),
                }),
            ),
            step(
                "summary",
                "收口",
                agent(
                    None,
                    true,
                    false,
                    "汇总各步骤的结论，不要修改任何文件。\
                     按实现、审查、测试分别写出它们自己的结论，不要改写或隐去其中的分歧和没有解决的问题，\
                     最后说明任务整体完成到什么程度。最后的回答第一行用一句话写出总的结果。",
                ),
            ),
        ],
    }
}
