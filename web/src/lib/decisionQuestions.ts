export type DecisionQuestionType = 'choice' | 'score' | 'noul';

export interface DecisionQuestionDraft {
  key: string;
  type: DecisionQuestionType;
  instructions: string;
  criteria: string;
  levels: string;
}

export const DEFAULT_DECISION_QUESTIONS: DecisionQuestionDraft[] = [
  {
    key: 'route',
    type: 'choice',
    instructions: 'Which team?',
    criteria: '{"billing":"Payments","tech":"Technical"}',
    levels: '',
  },
  {
    key: 'risk',
    type: 'score',
    instructions: 'Rate churn risk',
    criteria: '',
    levels: 'low\nmedium\nhigh',
  },
  {
    key: 'urgent',
    type: 'noul',
    instructions: 'Needs immediate attention?',
    criteria: '',
    levels: '',
  },
];

export function createDefaultDecisionQuestion(index: number): DecisionQuestionDraft {
  return {
    key: `q${index}`,
    type: 'choice',
    instructions: 'Choose the best option',
    criteria: '{"a":"Option A","b":"Option B"}',
    levels: '',
  };
}

export function buildDecisionQuestionsPayload(
  drafts: DecisionQuestionDraft[],
): Record<string, Record<string, unknown>> {
  const questions: Record<string, Record<string, unknown>> = {};

  for (const q of drafts) {
    const key = q.key.trim();
    if (!key) continue;

    const instructions = q.instructions.trim();
    if (!instructions) {
      throw new Error(`Question "${key}" requires non-empty instructions.`);
    }

    if (q.type === 'choice') {
      let parsed: unknown;
      try {
        parsed = JSON.parse(q.criteria);
      } catch {
        throw new Error(
          `Question "${key}" has invalid criteria JSON. Expected a JSON object with 2 to 255 options.`,
        );
      }
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error(
          `Question "${key}" criteria must be a JSON object with 2 to 255 options.`,
        );
      }
      const optionCount = Object.keys(parsed as Record<string, unknown>).length;
      if (optionCount < 2 || optionCount > 255) {
        throw new Error(
          `Question "${key}" criteria must contain between 2 and 255 options (got ${optionCount}).`,
        );
      }
      questions[key] = { type: 'choice', instructions, criteria: parsed };
    } else if (q.type === 'score') {
      const levels = q.levels
        .split('\n')
        .map((line) => line.trim())
        .filter(Boolean);
      if (levels.length < 2 || levels.length > 255) {
        throw new Error(
          `Question "${key}" score levels must have between 2 and 255 non-empty lines (got ${levels.length}).`,
        );
      }
      questions[key] = { type: 'score', instructions, criteria: levels };
    } else {
      questions[key] = { type: 'noul', instructions };
    }
  }

  if (Object.keys(questions).length === 0) {
    throw new Error('Add at least one question with a non-empty key.');
  }

  return questions;
}
