#!/usr/bin/env python3
"""发布全部演示 artifact，并给空的连接放入示例数据。

用法：python3 demos/publish.py [演示名 ...]
使用技能脚本 skill/artifact/scripts/artifact.py 的配置（art setup 保存的服务地址和 API Key）。
再次运行会更新同一批 artifact；已有数据的连接不会重复写入示例。
"""
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ART = [sys.executable, os.path.join(HERE, "..", "skill", "artifact", "scripts", "artifact.py")]

SEEDS = {
    "checklist": [
        ("checks", "add", {"title": "回归测试全部通过", "done": True}),
        ("checks", "add", {"title": "数据库迁移在预发环境演练", "done": True}),
        ("checks", "add", {"title": "准备回滚预案并指定负责人", "done": False}),
        ("checks", "add", {"title": "更新变更日志", "done": False}),
        ("checks", "add", {"title": "灰度 5%，观察 30 分钟", "done": False}),
        ("checks", "add", {"title": "通知客服团队上线时间", "done": False}),
    ],
    "signup": [
        ("signups", "set", {"key": "sample-1", "name": "阿青", "count": 2, "mode": "线下", "note": "地方财政那一章"}),
        ("signups", "set", {"key": "sample-2", "name": "老周", "count": 1, "mode": "线上", "note": ""}),
        ("signups", "set", {"key": "sample-3", "name": "Mia", "count": 1, "mode": "线下", "note": "城投债和土地财政的关系"}),
    ],
    "gantt": [
        ("plan", "add", {"title": "需求访谈", "start": "2027-01-04", "days": 5}),
        ("plan", "add", {"title": "信息架构", "start": "2027-01-11", "days": 4}),
        ("plan", "add", {"title": "视觉稿", "start": "2027-01-15", "days": 8}),
        ("plan", "add", {"title": "前端开发", "start": "2027-01-25", "days": 12}),
        ("plan", "add", {"title": "内容迁移", "start": "2027-02-01", "days": 7}),
        ("plan", "add", {"title": "测试与修复", "start": "2027-02-10", "days": 6}),
        ("plan", "add", {"title": "上线", "start": "2027-02-22", "days": 1}),
    ],
    "review": [
        ("notes", "add", {"para": "p1", "text": "6 次回滚的影响时长能不能分开列出？平均数掩盖了最长的那次。", "resolved": False}),
        ("notes", "add", {"para": "p4", "text": "1.2 倍的阈值依据是什么？低流量时段基线波动很大。", "resolved": False}),
        ("notes", "add", {"para": "p5", "text": "发布从 20 分钟变成 80 分钟，对晚上的发布窗口影响要写清楚。", "resolved": False}),
    ],
    "buzzer": [
        ("round", "set", {"key": "now", "n": 0, "open": False}),
    ],
}


def art(*args):
    r = subprocess.run(ART + list(args), capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(r.stderr.strip() or r.stdout.strip())
    return r.stdout


def main():
    names = sys.argv[1:] or list(SEEDS)
    for name in names:
        path = os.path.join(HERE, name)
        out = art("publish", path, "-m", "演示", "--json")
        res = json.loads(out[out.index("\n{") + 1:])
        aid = res["id"]
        seeded = {}
        for conn, action, args in SEEDS.get(name, []):
            if conn not in seeded:
                seeded[conn] = not json.loads(art("get", aid, conn))["items"]
            if seeded[conn]:
                art("do", aid, "%s.%s" % (conn, action), json.dumps(args, ensure_ascii=False), "--note", "示例数据")
        print("%-10s %s" % (name, res["url"]))


if __name__ == "__main__":
    main()
