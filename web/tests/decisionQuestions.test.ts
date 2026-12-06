import { describe, expect, test } from 'bun:test';
import {
  DEFAULT_DECISION_QUESTIONS,
  buildDecisionQuestionsPayload,
  createDefaultDecisionQuestion,
  type DecisionQuestionDraft,
} from '../src/lib/decisionQuestions';

describe('decisionQuestions payload builder', () => {
  test('DEFAULT_DECISION_QUESTIONS builds the verified upstream-compatible payload', () => {
    const payload = buildDecisionQuestionsPayload(DEFAULT_DECISION_QUESTIONS);

    expect(payload).toEqual({
      route: {
        type: 'choice',
        instructions: 'Which team?',
        criteria: { billing: 'Payments', tech: 'Technical' },
      },
      risk: {
        type: 'score',
        instructions: 'Rate churn risk',
        criteria: ['low', 'medium', 'high'],
      },
      urgent: {
        type: 'noul',
        instructions: 'Needs immediate attention?',
      },
    });
    expect(payload.urgent.criteria).toBeUndefined();
  });

  test('createDefaultDecisionQuestion creates a valid choice question draft with instructions', () => {
    const draft = createDefaultDecisionQuestion(4);
    expect(draft.key).toBe('q4');
    expect(draft.type).toBe('choice');
    const payload = buildDecisionQuestionsPayload([draft]);
    expect(payload).toEqual({
      q4: {
        type: 'choice',
        instructions: 'Choose the best option',
        criteria: { a: 'Option A', b: 'Option B' },
      },
    });
  });

  test('requires non-empty instructions for choice, score, and noul', () => {
    const cases: DecisionQuestionDraft[] = [
      { key: 'route', type: 'choice', instructions: '   ', criteria: '{"a":"A","b":"B"}', levels: '' },
      { key: 'risk', type: 'score', instructions: '', criteria: '', levels: 'low\nhigh' },
      { key: 'urgent', type: 'noul', instructions: ' ', criteria: '', levels: '' },
    ];
    for (const draft of cases) {
      expect(() => buildDecisionQuestionsPayload([draft])).toThrow(/instructions/);
    }
  });

  test('choice throws on invalid JSON, non-object JSON, null, array, empty object, or <2 options', () => {
    const badInputs = ['{bad json', '"just a string"', '["a","b"]', 'null', '{}', '{"only":"one"}'];
    for (const criteria of badInputs) {
      expect(() =>
        buildDecisionQuestionsPayload([
          { key: 'route', type: 'choice', instructions: 'Pick one', criteria, levels: '' },
        ]),
      ).toThrow();
    }
  });

  test('score throws when fewer than 2 non-empty levels are provided', () => {
    for (const levels of ['', '   \n  ', 'single']) {
      expect(() =>
        buildDecisionQuestionsPayload([
          { key: 'risk', type: 'score', instructions: 'Rate risk', criteria: '', levels },
        ]),
      ).toThrow(/2 and 255/);
    }
  });

  test('throws when list is empty or all keys are blank', () => {
    expect(() => buildDecisionQuestionsPayload([])).toThrow();
    expect(() =>
      buildDecisionQuestionsPayload([
        { key: '   ', type: 'noul', instructions: 'Any?', criteria: '', levels: '' },
      ]),
    ).toThrow();
  });
});
